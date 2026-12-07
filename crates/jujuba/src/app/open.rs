//! Opening the selected location in the user's editor. The app offers it only while the file on disk is the version
//! that the diff pane shows, because only then is the selected line the same line in the editor. A worker reads the
//! version of the file in the working copy before the editor opens.

use std::path::PathBuf;

use itertools::Itertools as _;
use model::{LineNumber, RepoPath, Side};
use outline::{Key, Level};
use repo::{BackendError, FileVersion, Stack, WorkingCopyFiles};

use crate::{
    app::{App, Effect, notice::Warning},
    commits::DiffState,
};

/// Why the selected location can't open in the editor.
#[derive(Debug, thiserror::Error)]
pub enum OpenInEditorError {
    #[error("Select a file to open")]
    NoFile,

    #[error("Removed lines aren't in the file")]
    RemovedLines,

    #[error("The diff of {0} is updating, so try again in a moment")]
    DiffUpdating(RepoPath),

    #[error("The version shown deletes this file")]
    Deleted,

    #[error("The working copy isn't in the range under review")]
    NoWorkingCopy,

    #[error("The working copy isn't snapshotted yet")]
    NotSnapshotted,

    #[error("The working copy is stale")]
    Stale,

    #[error("The snapshot of the working copy failed")]
    SnapshotFailed,

    #[error("This file differs from the working copy")]
    Differs,

    #[error("Failed to read the working copy's version of the file")]
    Read(#[source] BackendError),
}

/// A request to open the file at `path` in the editor at `line`, once a worker found that the working copy of `stack`
/// has `version` of the file.
#[derive(Debug)]
pub(crate) struct OpenRequest {
    pub(crate) stack: Stack,
    pub(crate) path: RepoPath,
    pub(crate) version: FileVersion,
    pub(crate) line: LineNumber,
}

impl OpenRequest {
    /// The file in the workspace and the line to open it at, or why it can't open: when the working copy has another
    /// version of the file.
    pub(crate) async fn check(&self) -> Result<(PathBuf, LineNumber), OpenInEditorError> {
        let version = self
            .stack
            .working_copy_version(&self.path)
            .await
            .map_err(OpenInEditorError::Read)?;
        if version.as_ref() != Some(&self.version) {
            return Err(OpenInEditorError::Differs);
        }

        Ok((self.stack.workspace().root().join(self.path.as_ref()), self.line))
    }
}

impl App {
    /// Asks a worker to check that the working copy has the version of the selected file that the diff pane shows, so
    /// that [`open_checked`](Self::open_checked) can open the selected line in the user's editor, or tells why it can't
    /// open.
    pub(super) fn open_in_editor(&mut self) {
        match self.open_request() {
            Ok(request) => self.effects.push(Effect::CheckOpen(Box::new(request))),
            Err(reason) => self.notify(Warning::CantOpen(reason)),
        }
    }

    /// Opens the location that a worker checked in the user's editor, or tells why it can't open.
    pub(super) fn open_checked(&mut self, result: Result<(PathBuf, LineNumber), OpenInEditorError>) {
        match result {
            Ok((path, line)) => self.effects.push(Effect::OpenFile { path, line: line.get() }),
            Err(reason) => self.notify(Warning::CantOpen(reason)),
        }
    }

    /// The request to open the selection in the editor: at the first line on the new side from the start of the
    /// selection, or at line 1 when a file is selected.
    fn open_request(&self) -> Result<OpenRequest, OpenInEditorError> {
        let stack = &self.stack.as_ref().ok_or(OpenInEditorError::NoFile)?.stack;
        let (path, version, line) = self.selected_location()?;
        let version = version.ok_or(OpenInEditorError::Deleted)?;
        let working_copy = stack.working_copy().ok_or(OpenInEditorError::NoWorkingCopy)?;
        match working_copy.files {
            WorkingCopyFiles::Snapshot { .. } => {}
            WorkingCopyFiles::Pending => return Err(OpenInEditorError::NotSnapshotted),
            WorkingCopyFiles::Stale => return Err(OpenInEditorError::Stale),
            WorkingCopyFiles::Failed { .. } => return Err(OpenInEditorError::SnapshotFailed),
        }

        Ok(OpenRequest {
            stack: stack.clone(),
            path: path.clone(),
            version: version.clone(),
            line,
        })
    }

    /// The path, the new version and the line of the selection, in the document that the panes show.
    fn selected_location(&self) -> Result<(&RepoPath, Option<&FileVersion>, LineNumber), OpenInEditorError> {
        let document = self.document();
        let tree = &document.tree;
        let (first, last) = match self.selection.nodes().filter(|nodes| nodes.is_in(tree)) {
            Some(nodes) => nodes.ends(tree),
            None => (self.head_node(), self.head_node()),
        };
        let entry = first.ancestor(Level::Entry).ok_or(OpenInEditorError::NoFile)?;
        let (_, file) = document.file_of(entry).ok_or(OpenInEditorError::NoFile)?;
        let version = file.key.after.as_ref();
        if first.level() == Level::Entry {
            return Ok((&file.path, version, LineNumber::from_index(0)));
        }
        if matches!(file.diff, DiffState::Outdated { .. }) {
            return Err(OpenInEditorError::DiffUpdating(file.path.clone()));
        }

        // The lines from the first end of the selection to the last, within the first end's file.
        let first_line = first
            .ancestor(Level::Line)
            .or_else(|| first.descendants(Level::Line).next())
            .ok_or(OpenInEditorError::RemovedLines)?;
        let last_line = last
            .ancestor(Level::Line)
            .or_else(|| last.descendants(Level::Line).next_back());
        let line = entry
            .descendants(Level::Line)
            .skip_while(|line| line.id() != first_line.id())
            .take_while_inclusive(|line| last_line.is_none_or(|last_line| line.id() != last_line.id()))
            .find_map(|line| match line.key() {
                Key::Line(key) if key.side == Side::New => Some(key.number),
                _ => None,
            })
            .ok_or(OpenInEditorError::RemovedLines)?;

        Ok((&file.path, version, line))
    }
}
