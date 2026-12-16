//! Opens a text input or a location in the working copy in the external editor.

use std::{
    fs,
    io::{self, Read as _},
    iter,
    path::PathBuf,
    sync::Arc,
};

use itertools::Itertools as _;
use jujuba_diff::{FileDiff, RowKind};
use jujuba_model::{LineNumber, Side, TextPosition};
use jujuba_outline::{Key, Level, Within};
use jujuba_repo::FileKind;
use ratatui_textarea::CursorMove;

use crate::{
    TextEditRequest,
    app::{App, EditorError, Effect, OverlayState, notice::Warning},
    content::PreparedDiff,
};

/// Why the selected location can't open in the editor.
#[derive(Debug, thiserror::Error)]
pub enum OpenInEditorError {
    #[error("Select a file to open")]
    NoFile,

    #[error("Select a line on the new side of the diff")]
    RemovedLines,

    #[error("The file is missing from the working copy")]
    MissingFile,

    #[error("Wait for the diff to load")]
    DiffLoading,

    #[error("The working copy no longer has the selected hunk")]
    HunkMissing,

    #[error("The working copy no longer has the selected line")]
    LineMissing,

    #[error("The working-copy file is too large to match the selection")]
    TooLarge,

    #[error("Failed to read the working-copy file")]
    Read(#[source] io::Error),

    #[error("The working-copy file contains invalid UTF-8")]
    Encoding(#[source] std::str::Utf8Error),
}

/// A selection to locate in the file on disk.
#[derive(Debug)]
pub(crate) struct OpenRequest {
    path: PathBuf,
    target: OpenTarget,
}

#[derive(Debug)]
enum OpenTarget {
    File,
    Hunk {
        diff: Arc<PreparedDiff>,
        index: usize,
        line: Option<LineNumber>,
        read_limit: u64,
    },
}

impl OpenRequest {
    /// Resolves the selection to a file and line in the working copy.
    pub(crate) fn locate(self) -> Result<(PathBuf, LineNumber), OpenInEditorError> {
        let metadata = fs::metadata(&self.path).map_err(|error| match error.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => OpenInEditorError::MissingFile,
            _ => OpenInEditorError::Read(error),
        })?;
        if !metadata.is_file() {
            return Err(OpenInEditorError::MissingFile);
        }

        let OpenTarget::Hunk {
            diff,
            index,
            line,
            read_limit,
        } = self.target
        else {
            return Ok((self.path, LineNumber::from_index(0)));
        };

        if metadata.len() > read_limit {
            return Err(OpenInEditorError::TooLarge);
        }

        let mut bytes = Vec::new();
        fs::File::open(&self.path)
            .and_then(|file| file.take(read_limit.saturating_add(1)).read_to_end(&mut bytes))
            .map_err(OpenInEditorError::Read)?;

        if bytes.len() as u64 > read_limit {
            return Err(OpenInEditorError::TooLarge);
        }

        let current = String::from_utf8(bytes).map_err(|error| OpenInEditorError::Encoding(error.utf8_error()))?;

        let text = diff.text.as_ref().expect("a text hunk has a text diff");
        let hunk = text
            .diff
            .hunk(index)
            .expect("the selected hunk is in the displayed diff");
        let changes = FileDiff::with_context(text.new.clone(), current, 0).map_err(|_| OpenInEditorError::TooLarge)?;

        // The added lines identify the hunk. Its context can change, so open at the first line that survives.
        let mut start = None;
        for row in hunk.rows() {
            let mapped = match row.kind {
                RowKind::Added { new } => Some(
                    changes
                        .find_equivalent_line(new)
                        .ok_or(OpenInEditorError::HunkMissing)?,
                ),
                RowKind::Context { new, .. } => changes.find_equivalent_line(new),
                RowKind::Removed { .. } => None,
            };
            start = start.or(mapped);
        }

        let start = start.ok_or(OpenInEditorError::HunkMissing)?;
        let line = match line {
            Some(line) => changes
                .find_equivalent_line(line)
                .ok_or(OpenInEditorError::LineMissing)?,
            None => start,
        };

        Ok((self.path, line))
    }
}

impl App {
    pub(super) fn open_in_editor(&mut self) {
        if let Some(input) = self.modes.input_mut() {
            let suffix = match input {
                OverlayState::Editor(_) => ".md",
                _ => ".txt",
            };

            let textarea = input.textarea_mut();
            let cursor = textarea.cursor();
            let lines = textarea.lines();
            let line = &lines[cursor.0];
            let byte = line.char_indices().nth(cursor.1).map_or(line.len(), |(byte, _)| byte);

            let id = self.requests.next();
            self.pending_text_edit = Some(id);
            self.effects.push(Effect::EditText(TextEditRequest {
                id,
                text: lines.join("\n"),
                cursor: TextPosition {
                    line: LineNumber::from_index(cursor.0.try_into().expect("the input has fewer than u32::MAX lines")),
                    byte,
                },
                suffix,
            }));
            return;
        }

        match self.open_request() {
            Ok(request) => self.effects.push(Effect::CheckOpen(Box::new(request))),
            Err(reason) => self.notify(Warning::CantOpen(reason)),
        }
    }

    pub(super) fn text_edited(&mut self, id: u64, result: Result<String, EditorError>) {
        if self.pending_text_edit != Some(id) {
            return;
        }

        self.pending_text_edit = None;

        let text = match result {
            Ok(text) => text,
            Err(error) => return self.report(&error),
        };

        let Some(input) = self.modes.input_mut() else {
            return;
        };

        let multiline = input.accepts_newlines();
        let textarea = input.textarea_mut();
        if text.split('\n').eq(textarea.lines().iter().map(String::as_str)) {
            return;
        }

        let text = if multiline { text } else { text.replace('\n', " ") };
        textarea.select_all();
        // `select_all` uses a cursor jump with 16-bit coordinates, so extend to the end of longer inputs too.
        textarea.move_cursor(CursorMove::Bottom);
        textarea.move_cursor(CursorMove::End);
        textarea.insert_str(text);
        self.input_changed();
    }

    pub(super) fn open_checked(&mut self, result: Result<(PathBuf, LineNumber), OpenInEditorError>) {
        match result {
            Ok((path, line)) => {
                self.stop_extending();
                self.effects.push(Effect::OpenFile { path, line: line.get() });
            }
            Err(reason) => self.notify(Warning::CantOpen(reason)),
        }
    }

    fn open_request(&self) -> Result<OpenRequest, OpenInEditorError> {
        let stack = &self.stack.as_ref().ok_or(OpenInEditorError::NoFile)?.stack;
        let document = self.document();
        let tree = &document.tree;

        let (first, last) = match self.selection.nodes().filter(|nodes| nodes.is_in(tree)) {
            Some(nodes) => nodes.ends(tree),
            None => (self.head_node(), self.head_node()),
        };

        let entry = first.ancestor(Level::Entry).ok_or(OpenInEditorError::NoFile)?;
        let (_, file) = document.file_of(entry).ok_or(OpenInEditorError::NoFile)?;
        let path = stack.workspace().root().join(file.path.as_ref());
        let version = file.shown_key().after.as_ref().or(file.shown_key().before.as_ref());

        if first.level() == Level::Entry
            || !file.shows_text()
            || version.is_some_and(|version| version.kind() == FileKind::Symlink)
        {
            return Ok(OpenRequest {
                path,
                target: OpenTarget::File,
            });
        }

        let diff = file.full.as_ref().ok_or(OpenInEditorError::DiffLoading)?;

        let (hunk, line) = if first.level() == Level::Hunk {
            (first, None)
        } else {
            let first_line = first.ancestor(Level::Line).expect("a line or token has a line");
            let last_line = last.ancestor(Level::Line).expect("a line or token has a line");
            let (node, number) = iter::once(first_line)
                .chain(Within::Node(entry).nodes_after(first_line, Level::Line))
                .take_while_inclusive(|line| line.id() != last_line.id())
                .find_map(|line| match line.key() {
                    Key::Line(key) if key.side == Side::New => Some((line, key.number)),
                    _ => None,
                })
                .ok_or(OpenInEditorError::RemovedLines)?;

            (
                node.ancestor(Level::Hunk).expect("a diff line has a hunk"),
                Some(number),
            )
        };

        let index = hunk.index_in_parent();
        let target = if diff.text.as_ref().and_then(|text| text.diff.hunk(index)).is_some() {
            OpenTarget::Hunk {
                diff: diff.clone(),
                index,
                line,
                read_limit: self.limits().diff as u64,
            }
        } else {
            // A mode change has a row of its own and opens the whole file.
            OpenTarget::File
        };

        Ok(OpenRequest { path, target })
    }
}
