//! The comment editor, and what a new comment refers to.

use std::ops::Range;

use itertools::Itertools as _;
use model::{ChangeId, CommitId, HunkId, LineNumber, RepoPath, Side, TextPosition};
use outline::{Key, Level, LineKey, Node, Part};
use ratatui::style::Style;
use ratatui_textarea::{CursorMove, TextArea};
use review::{Anchor, AnchorError, Body, ChangeRange, Comment, CommentId, CommentTarget, TextLevel, TextVersion};

use crate::{
    app::{App, Depth, Document, EditorError, OverlayState, models::ChangeLabel, notice::Warning},
    commits::{DescriptionModel, Entry, FileModel},
};

/// The comment editor: a text area, on a new comment or on an existing one.
pub(crate) struct CommentEditor {
    pub(crate) textarea: TextArea<'static>,

    /// What the comment is on, as the editor's header says it, such as `src/lib.rs:3-5`.
    pub(crate) place: String,

    written: Written,
}

impl CommentEditor {
    /// Replaces the text of the editor with `text`, with the cursor at its end, as a restored draft.
    pub(super) fn set_text(&mut self, text: &str) {
        self.textarea = text_area(text);
    }

    /// Whether saving the comment opens it again, as it was sent.
    pub(crate) fn reopens(&self) -> bool {
        matches!(self.written, Written::Existing { reopens: true, .. })
    }

    /// The editor of the comment `written`, which is on `place`, with `text`.
    fn new(written: Written, place: String, text: &str) -> Self {
        Self {
            textarea: text_area(text),
            place,
            written,
        }
    }
}

impl App {
    /// Opens the comment editor on the comment that `cc` edits, if there is one: on an open comment to edit it, and on
    /// a sent one to reopen it, rather than adding a second comment. Otherwise opens the editor on a new comment on the
    /// selection, in the document of its range.
    pub(super) fn open_editor(&mut self) {
        match self.comment_target() {
            Ok(Commented::Existing(id)) => self.open_existing_comment(id),
            Ok(Commented::New((commits, target))) => {
                let place = place(&commits, &target);
                let stack = self.stack.as_ref().expect("a new comment is on commits of the stack");
                // The selection's newest commit tells which copy of a divergent change the comment is on.
                let newest = (self.indices_of(&self.selection))
                    .map(|indices| *indices.start())
                    .filter(|&index| stack.change(index) == commits.newest())
                    .or_else(|| stack.index_of(commits.newest()))
                    .expect("a new comment is on commits of the stack");
                let written = Written::New {
                    written_on: stack.commit_id(newest).clone(),
                    commits,
                    target,
                };
                let editor = CommentEditor::new(written, place, "");
                self.modes.open_input(OverlayState::Editor(Box::new(editor)));
            }
            Err(reason) => self.notify(Warning::CantComment(reason)),
        }
    }

    /// Opens the comment editor on the comment at the head of the comments list, or warns that the list has none.
    pub(super) fn edit_selected_comment(&mut self) {
        match self.list().and_then(|list| list.head()).and_then(|item| item.comment()) {
            Some(id) => self.open_existing_comment(id),
            None => self.notify(Warning::NoComments),
        }
    }

    /// Saves the comment of the editor, and opens a sent one again. A blank text has nothing to save, so it closes the
    /// editor as `esc` does, also on an existing comment, because `d` and `cd` are what delete a comment.
    pub(super) fn save_comment(&mut self) {
        let Some(OverlayState::Editor(editor)) = self.modes.close_overlays() else {
            return;
        };
        let Some(body) = Body::new(&editor.textarea.lines().join("\n")) else {
            return;
        };
        let place = self.user_place();

        let new_comment_id = self.new_comment_id;
        let (summary, changes) = self.change_review(|review| match editor.written {
            Written::New {
                commits,
                written_on,
                target,
            } => {
                let added = review.add(Comment {
                    id: new_comment_id(),
                    commits,
                    written_on,
                    target,
                    body,
                    sent: false,
                });
                ("writing the comment", vec![added])
            }
            Written::Existing { id, .. } => {
                let reopened = review.reopen(id);
                let summary = if reopened.is_some() {
                    "reopening the comment"
                } else {
                    "editing the comment"
                };
                (summary, review.edit(id, body).into_iter().chain(reopened).collect())
            }
        });
        self.record(summary.to_owned(), changes, place);
    }

    /// Replaces the text of the editor with the text from the external editor.
    pub(super) fn edited(&mut self, result: Result<String, EditorError>) {
        match (result, self.modes.input_mut()) {
            (Ok(text), Some(OverlayState::Editor(editor))) => editor.textarea = text_area(&text),
            // The editor closed while the comment was in the external editor.
            (Ok(_), Some(OverlayState::Search(_) | OverlayState::Picker(_)) | None) => {}
            (Err(error), _) => self.report(&error),
        }
    }

    /// The comment that `cc` edits, as [`comment_to_edit`](Self::comment_to_edit) finds it, or else what a new comment
    /// on the selection refers to.
    fn comment_target(&self) -> Result<Commented, TargetError> {
        if let Some(id) = self.comment_to_edit() {
            return Ok(Commented::Existing(id));
        }

        let (Some(scope), Some(stack), Some(range)) =
            (self.scope(&self.selection), &self.stack, self.selection.commits())
        else {
            return Err(TargetError::Nothing);
        };
        let (document, tree) = (scope.document, &scope.document.tree);
        let (first, last) = match self.selection.nodes() {
            _ if self.selection.depth() == Depth::Stack => (scope.bound, scope.bound),
            Some(nodes) if nodes.is_in(tree) => nodes.ends(tree),
            _ => return Err(TargetError::Loading),
        };
        let commits = range.to_change_range(stack);
        let selected_folder = self
            .selection
            .nodes()
            .filter(|nodes| nodes.is_in(tree))
            .and_then(|nodes| match (nodes.anchor_part(tree), nodes.head_part(tree)) {
                (Part::Folder(anchor), Part::Folder(head)) if anchor == head => Some(head.key().clone()),
                _ => None,
            });
        let target = match selected_folder {
            Some(folder) => (commits, CommentTarget::Directory(folder)),
            None => document.comment_target(commits, first, last)?,
        };

        Ok(Commented::New(target))
    }

    /// Opens the comment editor on the comment `id`, if it exists.
    fn open_existing_comment(&mut self, id: CommentId) {
        let Some(comment) = self.comments.get(id) else {
            return;
        };
        let written = Written::Existing {
            id,
            reopens: comment.sent,
        };

        let place = place(&comment.commits, &comment.target);
        let editor = CommentEditor::new(written, place, comment.body.as_ref());
        self.modes.open_input(OverlayState::Editor(Box::new(editor)));
    }
}

/// Why the selection can't have a comment.
#[derive(Debug, thiserror::Error)]
pub enum TargetError {
    #[error("Select what the comment is about")]
    Nothing,

    #[error("The selection is still loading")]
    Loading,

    #[error("A comment can't span several files")]
    SeveralEntries,

    #[error("The diff of {0} is updating, so try again in a moment")]
    DiffUpdating(RepoPath),

    #[error("Failed to anchor the comment")]
    Anchor(#[from] AnchorError),
}

/// The comment that the editor writes.
enum Written {
    New {
        commits: ChangeRange,

        /// The commit of the newest change of `commits`.
        written_on: CommitId,

        target: CommentTarget,
    },

    Existing {
        id: CommentId,

        /// Whether the comment was sent, so that saving it opens it again, and it goes to the agent with the next
        /// yank.
        reopens: bool,
    },
}

/// What `cc` opens the comment editor on.
enum Commented {
    /// The comment that `cc` edits.
    Existing(CommentId),

    New(Target),
}

/// A new comment's commits and target.
pub(super) type Target = (ChangeRange, CommentTarget);

/// The ends of a selection that a comment refers to, in document order, within one entry.
struct Ends<'t> {
    /// The level of the ends, which is the level that the comment is written at.
    level: TextLevel,

    /// The first line of the first end and the last line of the last end: the line itself or the line of a token, and
    /// the first or the last line under a hunk or an entry. `None` for an end without lines.
    first_line: Option<Node<'t, HunkId>>,
    last_line: Option<Node<'t, HunkId>>,

    /// The indices of the tokens at the ends in their lines, if the ends are tokens.
    tokens: Option<(usize, usize)>,
}

impl Document {
    /// What a comment on the nodes from `first` to `last`, in document order, of the document, the document of the
    /// selected range `commits`, refers to: the commits, the description or a file as a whole, or text on one side of a
    /// file or of the description, such as lines or tokens. On several commits, text of a file is of the versions that
    /// their combined diff shows.
    pub(super) fn comment_target(
        &self,
        commits: ChangeRange,
        first: Node<'_, HunkId>,
        last: Node<'_, HunkId>,
    ) -> Result<Target, TargetError> {
        // The selection's nodes are inside one commit node, which bounds them.
        let commit = first.ancestor(Level::Commit).ok_or(TargetError::Nothing)?;
        let model = &self.commits[commit.index_in_parent()];
        if first.level() == Level::Commit {
            return Ok(commits_target(commits));
        }

        let entry = first
            .ancestor(Level::Entry)
            .expect("a node below a commit is in an entry");
        if last.ancestor(Level::Entry).map(Node::id) != Some(entry.id()) {
            return Err(TargetError::SeveralEntries);
        }
        let ends = Ends {
            level: match first.level() {
                Level::Root | Level::Commit => unreachable!("the ends are below the commit"),
                Level::Entry => TextLevel::Entry,
                Level::Hunk => TextLevel::Hunk,
                Level::Line => TextLevel::Line,
                Level::Token => TextLevel::Token,
            },
            first_line: first
                .descendants(Level::Line)
                .next()
                .or_else(|| first.ancestor(Level::Line)),
            last_line: last
                .descendants(Level::Line)
                .next_back()
                .or_else(|| last.ancestor(Level::Line)),
            tokens: (first.level() == Level::Token).then(|| (first.index_in_parent(), last.index_in_parent())),
        };

        match model.entry(entry.index_in_parent()) {
            Some(Entry::File(file)) => file.comment_target(commits, entry, &ends),
            Some(Entry::Description(description)) => description.comment_target(&model.change, commits, &ends),
            None => Err(TargetError::Nothing),
        }
    }
}

impl FileModel {
    /// A comment on the file, of `commits`, whose entry is `entry`: on the whole file, or on its selected lines or text
    /// on one side.
    fn comment_target(
        &self,
        commits: ChangeRange,
        entry: Node<'_, HunkId>,
        ends: &Ends<'_>,
    ) -> Result<Target, TargetError> {
        let path = &self.path;
        let whole_file = || (commits.clone(), CommentTarget::File { path: path.clone() });
        let (Some(first_line), Some(last_line)) = (ends.first_line, ends.last_line) else {
            return Ok(whole_file());
        };
        if ends.level == TextLevel::Entry || !self.shows_text() {
            return Ok(whole_file());
        }
        let (Some(shape), Some(full)) = (self.diff.current(), &self.full) else {
            return Err(TargetError::DiffUpdating(path.clone()));
        };
        let Some(text) = &full.text else {
            return Ok(whole_file());
        };

        // The lines from the first end to the last, which are on the new side if any of them is, since a context line
        // is on both sides, and on the old side if all of them are removed lines. Each comes with the byte where its
        // text starts.
        let (first_hunk, last_hunk) = (hunk_index(first_line), hunk_index(last_line));
        if shape.mode_hunk().is_some_and(|(index, _)| last_hunk >= index) {
            return Ok(whole_file());
        }
        let mut keys: Vec<(LineKey, usize)> = Vec::new();
        for hunk_index in first_hunk..=last_hunk {
            let hunk = text.diff.hunk(hunk_index).expect("the tree has the diff's hunks");
            let rows_start = if hunk_index == first_hunk {
                first_line.index_in_parent()
            } else {
                0
            };
            let rows_end = if hunk_index == last_hunk {
                last_line.index_in_parent() + 1
            } else {
                hunk.rows().len()
            };
            let lines = entry
                .child(hunk_index)
                .expect("the tree has the diff's hunks")
                .children();
            for (line, row) in lines.zip(hunk.rows()).take(rows_end).skip(rows_start) {
                if let Key::Line(key) = line.key() {
                    keys.push((key, row.byte_range().start));
                }
            }
        }
        let side = if keys.iter().any(|(key, _)| key.side == Side::New) {
            Side::New
        } else {
            Side::Old
        };
        let on_side = || keys.iter().filter(|(key, _)| key.side == side);
        let (Some(&(low, start)), Some(&(high, _))) = (
            on_side().min_by_key(|(key, _)| key.number),
            on_side().max_by_key(|(key, _)| key.number),
        ) else {
            return Ok(whole_file());
        };
        let (content_id, side_text) = match side {
            Side::Old => (&shape.old_id, &text.old),
            Side::New => (&shape.new_id, &text.new),
        };
        let Some(content_id) = content_id else {
            return Ok(whole_file());
        };

        // The lines of the range run from the start of its first line, so only they are read.
        let count = (high.number.get() - low.number.get() + 1) as usize;
        let lines = side_text[start..].lines().take(count).collect_vec();
        let ends_on_side = [first_line, last_line]
            .iter()
            .all(|line| matches!(line.key(), Key::Line(key) if key.side == side));
        let range = range(
            |line| {
                lines
                    .get((line.get() - low.number.get()) as usize)
                    .copied()
                    .unwrap_or("")
            },
            low.number,
            high.number,
            ends.tokens.filter(|_| ends_on_side),
        );
        let anchor = Anchor::new(TextVersion::new(content_id.as_ref()), range, lines.iter().copied())?;

        Ok((
            commits,
            CommentTarget::Text {
                path: path.clone(),
                side,
                anchor,
                level: ends.level,
            },
        ))
    }
}

impl DescriptionModel {
    /// A comment on the description, of one of `commits`: on the whole description, or on its selected lines or text.
    /// An empty description has nothing to anchor to, so the comment is on its commit as a whole.
    fn comment_target(&self, change: &ChangeId, commits: ChangeRange, ends: &Ends<'_>) -> Result<Target, TargetError> {
        if self.lines.is_empty() {
            return Ok(commits_target(ChangeRange::one(change.clone())));
        }

        let index = |line: Option<Node<'_, HunkId>>| line.map_or(0, Node::index_in_parent);
        let (low, high) = (index(ends.first_line), index(ends.last_line));
        let lines = (low..=high).map(|line| self.line(line));
        let range = range(
            |line| self.line(line.index() as usize),
            line_number(low),
            line_number(high),
            ends.tokens,
        );
        let anchor = Anchor::new(TextVersion::new(self.text.as_bytes()), range, lines)?;
        let target = CommentTarget::Description {
            change: change.clone(),
            anchor,
            level: ends.level,
        };

        Ok((commits, target))
    }
}

/// What a comment on `target` of `commits` is on, as the editor's header says it: the commits, such as `lwrpxmro` or
/// `lwrpxmro..ypypqrst`, the description of a commit, a folder, a file, or the lines of a file, such as
/// `src/lib.rs:3-5`.
fn place(commits: &ChangeRange, target: &CommentTarget) -> String {
    match target {
        CommentTarget::Commits if commits.is_one() => change_label(commits.newest()).to_owned(),
        CommentTarget::Commits => format!("{}..{}", change_label(commits.oldest()), change_label(commits.newest())),
        CommentTarget::Description { change, .. } => format!("description of {}", change_label(change)),
        CommentTarget::Directory(path) => format!("{path}/"),
        CommentTarget::File { path, .. } => path.to_string(),
        CommentTarget::Text { path, anchor, .. } => {
            let (first, last) = (anchor.range().start.line, anchor.last_line());
            if first == last {
                format!("{path}:{first}")
            } else {
                format!("{path}:{first}-{last}")
            }
        }
    }
}

/// A comment on `commits` as a whole.
fn commits_target(commits: ChangeRange) -> Target {
    (commits, CommentTarget::Commits)
}

/// The range of the whole lines from `first` to `last`, whose texts `line` gives, or of the text from the start of the
/// token `tokens.0` of the first line to the end of the token `tokens.1` of the last line.
fn range<'a>(
    line: impl Fn(LineNumber) -> &'a str,
    first: LineNumber,
    last: LineNumber,
    tokens: Option<(usize, usize)>,
) -> Range<TextPosition> {
    let token = |line_number: LineNumber, index: usize| diff::words(line(line_number)).nth(index);

    match tokens.map(|(start, end)| (token(first, start), token(last, end))) {
        Some((Some(start), Some(end))) => {
            TextPosition {
                line: first,
                byte: start.start,
            }..TextPosition {
                line: last,
                byte: end.end,
            }
        }
        // Whole lines end where the line after them starts, whose index is the last line's number.
        _ => TextPosition::line_start(first)..TextPosition::line_start(LineNumber::from_index(last.get())),
    }
}

/// The index of the hunk of `line`, a file's line, in its file.
fn hunk_index(line: Node<'_, HunkId>) -> usize {
    line.parent().expect("a file's line is in a hunk").index_in_parent()
}

fn line_number(index: usize) -> LineNumber {
    LineNumber::from_index(u32::try_from(index).expect("a text has fewer lines than `LineNumber` can count"))
}

/// How the header of the comment editor names `change`: by the first characters of its change ID.
fn change_label(change: &ChangeId) -> &str {
    ChangeLabel {
        id: change,
        prefix_len: 0,
    }
    .shown()
    .1
}

/// A text area with `text`, and the cursor at its end.
fn text_area(text: &str) -> TextArea<'static> {
    let mut textarea = TextArea::new(text.lines().map(str::to_owned).collect());
    // The line of the cursor looks like the others, rather than underlined as ratatui-textarea draws it by default.
    textarea.set_cursor_line_style(Style::new());
    textarea.move_cursor(CursorMove::Bottom);
    textarea.move_cursor(CursorMove::End);

    textarea
}
