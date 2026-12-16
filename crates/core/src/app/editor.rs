//! The comment editor, and what a new comment refers to.

use std::{collections::VecDeque, ops::Range};

use itertools::Itertools as _;
use jujuba_model::{ChangeId, CommitId, HunkId, LineNumber, RepoPath, Side, TextPosition};
use jujuba_outline::{Key, Level, LineKey, Node, Part};
use jujuba_review::{
    Anchor, AnchorError, Body, ChangeRange, Comment, CommentId, CommentTarget, CommentTargets, TextLevel, TextVersion,
};
use ratatui::style::Style;
use ratatui_textarea::{CursorMove, TextArea};

use crate::{
    app::{App, CHANGE_ID_LEN, Depth, Document, OverlayState, notice::Warning},
    commits::{DescriptionModel, Entry, FileModel},
};

/// The comment editor: a text area, on a new comment or on an existing one.
pub(crate) struct CommentEditor {
    pub(crate) textarea: TextArea<'static>,

    /// What the comment is on, as the editor's header says it, such as `src/lib.rs:3-5`.
    pub(crate) place: String,

    written: Written,

    /// Remaining comments to edit one after another when `ce` edits several comments.
    batch: Option<EditBatch>,
}

/// Progress through a sequence of comments opened one at a time by `ce`.
struct EditBatch {
    index: usize,
    total: usize,
    remaining: VecDeque<CommentId>,
}

impl CommentEditor {
    /// Whether saving the comment opens it again, as it was yanked.
    pub(crate) fn reopens(&self) -> bool {
        matches!(self.written, Written::Existing { reopens: true, .. })
    }

    /// Position in a multi-comment edit sequence (`1`-based index and total), if editing more than one comment.
    pub(crate) fn batch_progress(&self) -> Option<(usize, usize)> {
        self.batch.as_ref().map(|batch| (batch.index, batch.total))
    }

    pub(super) fn draft(&self) -> Option<(CommentId, &CommitId, &CommentTargets)> {
        match &self.written {
            Written::New {
                id,
                written_on,
                targets,
                ..
            } => Some((*id, written_on, targets)),
            Written::Existing { .. } => None,
        }
    }

    pub(crate) fn outdated_count(&self, app: &App) -> usize {
        match self.written {
            Written::New { id, .. } | Written::Existing { id, .. } => app.comment_outdated_count(id),
        }
    }

    /// The editor of the comment `written`, which is on `place`, with `text`.
    fn new(written: Written, place: String, text: &str, batch: Option<EditBatch>) -> Self {
        Self {
            textarea: text_area(text),
            place,
            written,
            batch,
        }
    }
}

impl App {
    /// Opens the comment editor on a new comment on the selection, in the document of its range.
    pub(super) fn open_editor(&mut self) {
        match self.new_comment_target() {
            Ok((commits, targets)) => {
                let place = place(&commits, &targets);
                let stack = self.stack.as_ref().expect("a new comment is on commits of the stack");
                // The selection's newest commit tells which copy of a divergent change the comment is on.
                let newest = (self.indices_of(&self.selection))
                    .map(|indices| *indices.start())
                    .filter(|&index| stack.change(index) == commits.newest())
                    .or_else(|| stack.index_of(commits.newest()))
                    .expect("a new comment is on commits of the stack");
                let written = Written::New {
                    id: (self.new_comment_id)(),
                    written_on: stack.commit_id(newest).clone(),
                    commits,
                    targets,
                };
                let editor = CommentEditor::new(written, place, "", None);
                self.modes.open_input(OverlayState::Editor(Box::new(editor)));
            }
            Err(reason) => self.notify(Warning::CantComment(reason)),
        }
    }

    /// Opens the comment editor on the comments of the selection or the comments list, one comment at a time, or warns
    /// that there are no comments to edit.
    pub(super) fn edit_comments(&mut self) {
        let mut queue: VecDeque<CommentId> = self
            .comments_to_act_on()
            .filter(|&id| self.comments.get(id).is_some())
            .collect();
        let total = queue.len();
        let Some(first) = queue.pop_front() else {
            return self.notify(Warning::NoComments);
        };
        let batch = (total > 1).then_some(EditBatch {
            index: 1,
            total,
            remaining: queue,
        });
        self.open_existing_comment(first, batch);
    }

    /// Saves the comment of the editor, and opens a yanked one again. A blank text has nothing to save, so it keeps the
    /// existing comment untouched (because `cd` is what deletes a comment). When editing a batch of comments via `ce`,
    /// advances to the next comment in the batch.
    pub(super) fn save_comment(&mut self) {
        let Some(OverlayState::Editor(editor)) = self.modes.close_overlays() else {
            return;
        };
        let CommentEditor {
            textarea,
            written,
            mut batch,
            ..
        } = *editor;

        if let Some(body) = Body::new(&textarea.lines().join("\n")) {
            let place = self.user_place();
            let (summary, changes) = self.change_review(|review| match written {
                Written::New {
                    id,
                    commits,
                    written_on,
                    targets,
                } => {
                    let added = review.add(Comment {
                        id,
                        commits,
                        written_on,
                        targets,
                        body,
                        yanked: false,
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
            self.stop_extending();
        }

        if let Some(ref mut batch_state) = batch {
            while let Some(next) = batch_state.remaining.pop_front() {
                batch_state.index += 1;
                if self.comments.get(next).is_some() {
                    self.open_existing_comment(next, batch);
                    return;
                }
            }
        }
    }

    /// What a new comment on the selection refers to.
    fn new_comment_target(&self) -> Result<Target, TargetError> {
        let (Some(scope), Some(stack), Some(range)) =
            (self.scope(&self.selection), &self.stack, self.selection.commits())
        else {
            return Err(TargetError::Nothing);
        };
        let (document, tree) = (scope.document, &scope.document.tree);
        let commits = range.to_change_range(stack);
        if self.selection.depth() == Depth::Stack {
            return Ok((commits, CommentTargets::one(CommentTarget::Commits)));
        }
        let Some(nodes) = self.selection.nodes().filter(|nodes| nodes.is_in(tree)) else {
            return Err(TargetError::Loading);
        };
        let (commits, targets) = match (nodes.anchor_part(tree), nodes.head_part(tree)) {
            (Part::Folder(anchor), Part::Folder(head)) if anchor == head => (
                commits,
                CommentTargets::one(CommentTarget::Directory(head.key().clone())),
            ),
            _ => document.comment_targets(commits, nodes)?,
        };

        Ok((commits, targets))
    }

    /// Opens the comment editor on the comment `id`, if it exists.
    fn open_existing_comment(&mut self, id: CommentId, batch: Option<EditBatch>) {
        let Some(comment) = self.comments.get(id) else {
            return;
        };
        let written = Written::Existing {
            id,
            reopens: comment.yanked,
        };

        let place = place(&comment.commits, &comment.targets);
        let editor = CommentEditor::new(written, place, comment.body.as_ref(), batch);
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

    #[error("The diff of {0} is updating, so try again in a moment")]
    DiffUpdating(RepoPath),

    #[error("Failed to anchor the comment")]
    Anchor(#[from] AnchorError),
}

/// The comment that the editor writes.
enum Written {
    New {
        id: CommentId,
        commits: ChangeRange,

        /// The commit of the newest change of `commits`.
        written_on: CommitId,

        targets: CommentTargets,
    },

    Existing {
        id: CommentId,

        /// Whether the comment was yanked, so that saving it opens it again, and it goes to the agent with the next
        /// yank.
        reopens: bool,
    },
}

/// A new comment's commits and target.
type Target = (ChangeRange, CommentTargets);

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

impl<'t> Ends<'t> {
    fn new(start: Node<'t, HunkId>, end: Node<'t, HunkId>, level: Level) -> Self {
        Self {
            level: match level {
                Level::Entry => TextLevel::Entry,
                Level::Hunk => TextLevel::Hunk,
                Level::Line => TextLevel::Line,
                Level::Token => TextLevel::Token,
                Level::Root | Level::Commit => unreachable!("the selection is inside entries"),
            },
            first_line: start
                .descendants(Level::Line)
                .next()
                .or_else(|| start.ancestor(Level::Line)),
            last_line: end
                .descendants(Level::Line)
                .next_back()
                .or_else(|| end.ancestor(Level::Line)),
            tokens: (level == Level::Token).then(|| (start.index_in_parent(), end.index_in_parent())),
        }
    }
}

impl Document {
    /// Anchors a comment to each entry covered by the selection, using only the selected nodes in each entry.
    fn comment_targets(
        &self,
        commits: ChangeRange,
        selected: &jujuba_outline::Selection,
    ) -> Result<Target, TargetError> {
        let tree = &self.tree;
        let mut entries = selected.at(tree, Level::Entry);
        let first_entry = entries.next();
        let second_entry = entries.next();
        let is_single = second_entry.is_none();
        let (first, last) = selected.ends(tree);
        let level = selected.level();
        let mut targets = Vec::new();
        let mut commits = commits;
        for entry in first_entry.into_iter().chain(second_entry).chain(entries) {
            let commit = entry.ancestor(Level::Commit).expect("an entry belongs to a commit");
            let model = &self.commits[commit.index_in_parent()];
            let start = if first.ancestor(Level::Entry).is_some_and(|node| node.id() == entry.id()) {
                first
            } else {
                entry.descendants(level).next().unwrap_or(entry)
            };
            let end = if last.ancestor(Level::Entry).is_some_and(|node| node.id() == entry.id()) {
                last
            } else {
                entry.descendants(level).next_back().unwrap_or(entry)
            };

            match model.entry(entry.index_in_parent()) {
                Some(Entry::File(file)) => {
                    if selected.covers(entry) {
                        targets.push(CommentTarget::File {
                            path: file.path.clone(),
                        });
                        continue;
                    }
                    let (Some(first_hunk), Some(last_hunk)) = (start.ancestor(Level::Hunk), end.ancestor(Level::Hunk))
                    else {
                        continue;
                    };
                    let mut whole_file = false;
                    for hunk in std::iter::once(first_hunk)
                        .chain(first_hunk.following(Level::Hunk))
                        .take_while(|hunk| hunk.cmp_in_document(last_hunk).is_le())
                        .filter(|&hunk| selected.meets(hunk))
                    {
                        let start = if hunk.id() == first_hunk.id() {
                            Some(start)
                        } else {
                            hunk.descendants(level).next()
                        };
                        let end = if hunk.id() == last_hunk.id() {
                            Some(end)
                        } else {
                            hunk.descendants(level).next_back()
                        };
                        if let Some((start, end)) = start.zip(end) {
                            let target = file.comment_target(entry, &Ends::new(start, end, level))?;
                            if matches!(target, CommentTarget::File { .. }) && std::mem::replace(&mut whole_file, true)
                            {
                                continue;
                            }
                            targets.push(target);
                        }
                    }
                }
                Some(Entry::Description(description)) => {
                    if is_single && description.lines.is_empty() {
                        commits = ChangeRange::one(model.change.clone());
                    }
                    targets.push(description.comment_target(&model.change, &Ends::new(start, end, level))?);
                }
                None => return Err(TargetError::Nothing),
            }
        }

        Ok((commits, CommentTargets::new(targets).ok_or(TargetError::Nothing)?))
    }
}

impl FileModel {
    /// A comment on the file, of `commits`, whose entry is `entry`: on the whole file, or on its selected lines or text
    /// on one side.
    fn comment_target(&self, entry: Node<'_, HunkId>, ends: &Ends<'_>) -> Result<CommentTarget, TargetError> {
        let path = &self.path;
        let whole_file = || CommentTarget::File { path: path.clone() };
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

        Ok(CommentTarget::Text {
            path: path.clone(),
            side,
            anchor,
            level: ends.level,
        })
    }
}

impl DescriptionModel {
    /// A comment on the description, of one of `commits`: on the whole description, or on its selected lines or text.
    /// An empty description has nothing to anchor to, so the comment is on its commit as a whole.
    fn comment_target(&self, change: &ChangeId, ends: &Ends<'_>) -> Result<CommentTarget, TargetError> {
        if self.lines.is_empty() {
            return Ok(CommentTarget::Commits);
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

        Ok(target)
    }
}

/// What a comment on `target` of `commits` is on, as the editor's header says it: the commits, such as `lwrpxmro` or
/// `lwrpxmro..ypypqrst`, the description of a commit, a folder, a file, or the lines of a file, such as
/// `src/lib.rs:3-5`.
fn place(commits: &ChangeRange, targets: &CommentTargets) -> String {
    if targets.len() > 1 {
        return format!("{} locations", targets.len());
    }

    match targets.first() {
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

/// The range of the whole lines from `first` to `last`, whose texts `line` gives, or of the text from the start of the
/// token `tokens.0` of the first line to the end of the token `tokens.1` of the last line.
fn range<'a>(
    line: impl Fn(LineNumber) -> &'a str,
    first: LineNumber,
    last: LineNumber,
    tokens: Option<(usize, usize)>,
) -> Range<TextPosition> {
    let token = |line_number: LineNumber, index: usize| jujuba_diff::words(line(line_number)).nth(index);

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
    let id: &str = change.as_ref();

    &id[..id.len().min(CHANGE_ID_LEN)]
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
