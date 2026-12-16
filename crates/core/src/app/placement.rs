//! Domain placement of inline comments onto commits, entries, and hunk lines, independent of visual diff layout or
//! split mode.
//!
//! Each commit's placements are cached by `(commit.revision(), comments_placement_revision)` so toggling split mode,
//! resizing the terminal, or editing a comment's body/yanked state never recomputes placements.

use std::{
    collections::HashMap,
    iter,
    ops::{Range, RangeInclusive},
};

use jujuba_diff::RowKind;
use jujuba_model::{ChangeId, LineNumber, Side};
use jujuba_review::CommentTarget;

use crate::{
    app::comments::TargetId,
    commits::{CommitModel, DescriptionModel, FileModel, Revision},
    content::ShapeBody,
};

/// Read-only view of placed text comments consumed by [`CommentPlacements`].
pub trait PlacedComments {
    /// The revision of shown comment placements across the stack.
    fn all_placement_revision(&self) -> Revision;

    /// The placement revision of comments on `change`, if any ever showed there.
    fn placement_revision(&self, change: &ChangeId) -> Option<Revision>;

    /// The placed text comments within `changes`, starting at stack index `first`.
    fn text_comments_within<'a>(
        &'a self,
        changes: &'a [ChangeId],
        first: usize,
    ) -> impl Iterator<Item = PlacedTarget<'a>>;
}

/// A placed text comment target within a commit model's range.
pub struct PlacedTarget<'a> {
    pub id: TargetId,
    pub target: &'a CommentTarget,
    pub line: Option<LineNumber>,
    pub outdated: bool,
    /// 0-based inclusive range of indices into the `changes` slice passed to [`PlacedComments::text_comments_within`].
    pub range: RangeInclusive<usize>,
}

/// The domain comment placements of the commits of a document, cached per commit by commit and comment placement
/// revisions.
#[derive(Default)]
pub struct CommentPlacements {
    commits: Vec<CommitPlacements>,

    /// The commit and slot of each comment target that the document places.
    comments: HashMap<TargetId, (usize, usize)>,

    /// Placements that no commit uses anymore, whose memory the next placements reuse.
    spare: Vec<CommitPlacements>,
}

impl CommentPlacements {
    /// Updates placements for commits whose model or comment placements changed since the last update, keeping
    /// unchanged commits. Returns whether any commit's placements or order changed.
    pub fn update<C: PlacedComments>(&mut self, commits: &[CommitModel], comments: Option<&C>) -> bool {
        // A range of several commits shows the comments on the ranges and the commits in it.
        let key = |commit: &CommitModel| {
            let comments = comments.and_then(|comments| match commit.is_combined() {
                false => comments.placement_revision(&commit.change),
                true => Some(comments.all_placement_revision()),
            });

            (Some(commit.revision()), comments)
        };
        if self.commits.len() == commits.len()
            && self
                .commits
                .iter()
                .zip(commits)
                .all(|(placed, commit)| placed.key == key(commit))
        {
            return false;
        }

        // Fast path when the document's commits kept their identity order: update only the changed commits in place
        // without allocating a temporary `HashMap`.
        if self.commits.len() == commits.len()
            && iter::zip(&self.commits, commits).all(|(placed, commit)| placed.change == commit.change)
        {
            for (index, (placed, commit)) in iter::zip(&mut self.commits, commits).enumerate() {
                let new_key = key(commit);
                if placed.key != new_key {
                    placed.build(commit, index, comments, new_key);
                }
            }
        } else {
            let mut old: HashMap<_, CommitPlacements> =
                self.commits.drain(..).map(|placed| (placed.key, placed)).collect();

            for (index, commit) in commits.iter().enumerate() {
                let new_key = key(commit);
                let placed = old.remove(&new_key).unwrap_or_else(|| {
                    let mut placed = self.spare.pop().unwrap_or_default();
                    placed.build(commit, index, comments, new_key);

                    placed
                });
                self.commits.push(placed);
            }

            self.spare.extend(old.into_values());
            // A few spare buffers are enough for the commits that an update changes.
            self.spare.truncate(4);
        }

        // Any pass past the early-exit check changed keys, count, or commit order, so rebuild the target index.
        self.comments.clear();
        for (index, placed) in self.commits.iter().enumerate() {
            for (slot, comment) in placed.comments.iter().enumerate() {
                self.comments.insert(comment.id, (index, slot));
            }
        }

        true
    }

    /// The placements of the commit at `index`.
    pub(crate) fn commit(&self, index: usize) -> Option<&CommitPlacements> {
        self.commits.get(index)
    }

    /// The placed comment in `slot` of the commit at `commit`.
    pub(crate) fn comment(&self, commit: usize, slot: usize) -> &PlacedComment {
        &self.commits[commit].comments[slot]
    }

    /// The commit index and slot of `id`, if the document places it.
    pub(crate) fn slot_of(&self, id: TargetId) -> Option<(usize, usize)> {
        self.comments.get(&id).copied()
    }

    /// The commit of `id` and the node that it attaches under, if the document places it.
    pub(crate) fn place_of(&self, id: TargetId) -> Option<(usize, Under)> {
        self.placed(id).map(|(commit, placed)| (commit, placed.under))
    }

    /// The commit of `id` and how it is placed there, if the document places it.
    pub(crate) fn placed(&self, id: TargetId) -> Option<(usize, &PlacedComment)> {
        let (commit, slot) = self.slot_of(id)?;

        Some((commit, self.comment(commit, slot)))
    }

    /// The comments placed under the entry at `entry` of the commit at `commit` and its lines, in canonical document
    /// order.
    pub(crate) fn entry_comments(&self, commit: usize, entry: usize) -> &[PlacedComment] {
        self.commits.get(commit).map_or(&[], |placed| {
            placed
                .entries
                .get(entry)
                .map_or(&[][..], |entry| &placed.comments[entry.comments.clone()])
        })
    }

    /// The bytes of `line` on `side` of `entry` in `commit`, which is `len` bytes long, covered by placed comments'
    /// anchored text. Outdated comments cover another version of the line and therefore none of its bytes.
    pub(crate) fn commented_bytes(
        &self,
        commit: usize,
        entry: usize,
        side: Side,
        line: LineNumber,
        len: usize,
    ) -> impl Iterator<Item = Range<usize>> {
        let (texts, longest) = self
            .commits
            .get(commit)
            .and_then(|placed| {
                let entry = placed.entries.get(entry)?;
                let texts = &placed.texts[entry.texts.clone()];

                Some((texts, entry.longest_text))
            })
            .unwrap_or_default();
        // The texts are sorted by their last lines, and none spans more than `longest` lines, so those that hold the
        // line end from the line to `longest` lines after it.
        let first = texts.partition_point(|text| (text.side, text.last) < (side, line));

        texts[first..]
            .iter()
            .take_while(move |text| text.side == side && text.last.index() - line.index() <= longest)
            .filter(move |text| text.first <= line)
            .map(move |text| {
                let start = if text.first == line { text.start } else { 0 };
                let end = text.end.filter(|_| text.last == line).unwrap_or(len);

                start..end
            })
    }
}

/// Comment placements of one commit.
#[derive(Default)]
pub(crate) struct CommitPlacements {
    change: ChangeId,

    /// The revisions of the commit and its comment placements.
    key: (Option<Revision>, Option<Revision>),

    /// The comments placed in this commit, in canonical document order.
    comments: Vec<PlacedComment>,

    entries: Vec<EntryPlacements>,

    /// The anchored text spans of the comments in each entry, sorted by `(side, last)`.
    texts: Vec<CommentedText>,
}

impl CommitPlacements {
    /// All comments placed in this commit, indexed by slot.
    pub(crate) fn comments(&self) -> &[PlacedComment] {
        &self.comments
    }

    /// The placement ranges of `entry`, if present.
    pub(crate) fn entry(&self, entry: usize) -> Option<&EntryPlacements> {
        self.entries.get(entry)
    }

    /// The slot range in [`comments`](Self::comments) of comments attached to individual lines of `entry`, sorted by
    /// `(hunk, line)`.
    pub(crate) fn entry_line_slots(&self, entry: usize) -> Range<usize> {
        self.entries.get(entry).map_or(0..0, EntryPlacements::line_comments)
    }

    fn build<C: PlacedComments>(
        &mut self,
        commit: &CommitModel,
        index: usize,
        comments: Option<&C>,
        key: (Option<Revision>, Option<Revision>),
    ) {
        self.change.clone_from(&commit.change);
        self.key = key;
        self.comments.clear();
        self.entries.clear();
        self.texts.clear();

        let on_entries = comments
            .map(|comments| commit.comments_by_entry(index, comments))
            .unwrap_or_default();

        if let Some(description) = commit.description() {
            self.place_description(description, on_entries.get(&0).map(Vec::as_slice));
        }

        for (file_index, file) in commit.files().iter().enumerate() {
            let entry = commit.file_entry(file_index);
            self.place_file(entry, file, on_entries.get(&entry).map(Vec::as_slice));
        }
    }

    fn place_description(&mut self, description: &DescriptionModel, comments: Option<&[EntryComment]>) {
        let before_start = self.comments.len();
        let Some(comments) = comments.filter(|comments| !comments.is_empty()) else {
            self.push_entry(before_start..before_start, before_start..before_start, &[]);
            return;
        };

        let mut unplaced = UnplacedComments::new(comments);
        unplaced.place_without_line(self, Under::Entry(0));
        let before_end = self.comments.len();

        let count = description.lines.len() as u32;
        for line in 0..count {
            let number = LineNumber::from_index(line);
            let under = Under::Line {
                entry: 0,
                hunk: 0,
                line,
            };
            unplaced.start(under, Side::New, number);
            unplaced.place_line(self, under, Side::New, number);
        }

        let after_start = self.comments.len();
        unplaced.place_rest(self, Under::Entry(0));
        let after_end = self.comments.len();

        self.push_entry(before_start..before_end, after_start..after_end, comments);
    }

    fn place_file(&mut self, entry: usize, file: &FileModel, comments: Option<&[EntryComment]>) {
        let before_start = self.comments.len();
        let Some(comments) = comments.filter(|comments| !comments.is_empty()) else {
            self.push_entry(before_start..before_start, before_start..before_start, &[]);
            return;
        };

        let mut unplaced = UnplacedComments::new(comments);
        unplaced.place_without_line(self, Under::Entry(entry));
        let before_end = self.comments.len();

        if let Some(ShapeBody::Text(text)) = file.diff.shape().map(|shape| &shape.body) {
            for (hunk_index, hunk) in text.hunks.iter().enumerate() {
                for (line, kind) in text.row_kinds(hunk).enumerate() {
                    let under = Under::Line {
                        entry,
                        hunk: hunk_index,
                        line: line as u32,
                    };
                    match kind {
                        RowKind::Context { old, new } => {
                            unplaced.start(under, Side::Old, old);
                            unplaced.start(under, Side::New, new);
                            unplaced.place_line(self, under, Side::Old, old);
                            unplaced.place_line(self, under, Side::New, new);
                        }
                        RowKind::Removed { old } => {
                            unplaced.start(under, Side::Old, old);
                            unplaced.place_line(self, under, Side::Old, old);
                        }
                        RowKind::Added { new } => {
                            unplaced.start(under, Side::New, new);
                            unplaced.place_line(self, under, Side::New, new);
                        }
                    }
                }
            }
        }

        let after_start = self.comments.len();
        unplaced.place_rest(self, Under::Entry(entry));
        let after_end = self.comments.len();

        self.push_entry(before_start..before_end, after_start..after_end, comments);
    }

    fn push_entry(&mut self, before: Range<usize>, after: Range<usize>, comments: &[EntryComment]) {
        let texts_start = self.texts.len();
        self.texts.extend(comments.iter().filter_map(|comment| comment.text));
        self.texts[texts_start..].sort_unstable_by_key(|text| (text.side, text.last));
        let longest_text = self.texts[texts_start..]
            .iter()
            .map(|text| text.last.index() - text.first.index())
            .max()
            .unwrap_or(0);
        self.entries.push(EntryPlacements {
            comments: before.start..after.end,
            before,
            after,
            texts: texts_start..self.texts.len(),
            longest_text,
        });
    }

    fn push_comment(&mut self, id: TargetId, first: Under, under: Under) {
        self.comments.push(PlacedComment { id, first, under });
    }
}

/// Slot and text ranges of comments placed on one entry of a commit.
#[derive(Clone, Debug)]
pub(crate) struct EntryPlacements {
    /// All comment slots belonging to this entry, in canonical document order.
    comments: Range<usize>,

    /// Comments placed at the start of the entry, before its hunks or lines.
    pub(crate) before: Range<usize>,

    /// Comments placed at the end of the entry, because their target lines are not in any hunk.
    pub(crate) after: Range<usize>,

    /// The anchored text spans of the entry's comments in [`CommitPlacements::texts`], sorted by `(side, last)`.
    texts: Range<usize>,

    /// The most lines that a text in `texts` spans after its first.
    longest_text: u32,
}

impl EntryPlacements {
    /// The slot range of comments attached to individual lines of this entry, sorted by `(hunk, line)`.
    fn line_comments(&self) -> Range<usize> {
        self.before.end..self.after.start
    }
}

/// A comment target placed in a commit, and the nodes where its anchored text starts and where it attaches.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PlacedComment {
    pub(crate) id: TargetId,

    /// The first line of the comment's text that the commit shows, or `under` where it shows none.
    pub(crate) first: Under,

    pub(crate) under: Under,
}

/// The node of a commit that an inline comment attaches under: the entry (for a comment at the start of its text or on
/// a line that no hunk shows) or a hunk line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Under {
    Entry(usize),

    /// A line of a hunk of an entry. `line` is the line's index among the hunk's lines.
    Line {
        entry: usize,
        hunk: usize,
        line: u32,
    },
}

/// A comment of an entry, with what domain placement needs.
#[derive(Clone, Copy, Debug)]
struct EntryComment {
    id: TargetId,
    side: Side,

    /// The comment's text, or `None` where the text isn't known, as for an outdated comment.
    text: Option<CommentedText>,

    /// The line of the comment's side that the comment attaches under, or `None` for the start of the entry.
    line: Option<LineNumber>,
}

/// Where the text of a comment is, on the comment's side.
#[derive(Clone, Copy, Debug)]
struct CommentedText {
    side: Side,

    /// The line where the text starts, and the byte of the line where it starts.
    first: LineNumber,
    start: usize,

    /// The line of the text's last character, and the byte of the line where the text ends, or `None` where it ends
    /// with the line.
    last: LineNumber,
    end: Option<usize>,
}

/// The comments of an entry, sorted by their lines, placed one after the other as the entry's lines are scanned in
/// order.
struct UnplacedComments<'a> {
    comments: &'a [EntryComment],
    placed: Vec<bool>,

    /// The first line of each comment's text that the entry shows, once seen.
    starts: Vec<Option<Under>>,

    /// For each side, the indices of comments on its lines in line-number order.
    by_line: [Cursor; 2],

    /// For each side, the indices of comments with known text in start-line order.
    by_first: [Cursor; 2],
}

#[derive(Default)]
struct Cursor {
    indices: Vec<usize>,
    next: usize,
}

impl Cursor {
    fn peek(&self) -> Option<usize> {
        self.indices.get(self.next).copied()
    }
}

impl<'a> UnplacedComments<'a> {
    fn new(comments: &'a [EntryComment]) -> Self {
        let mut by_line = [Cursor::default(), Cursor::default()];
        let mut by_first = [Cursor::default(), Cursor::default()];
        for (index, comment) in comments.iter().enumerate() {
            if comment.line.is_some() {
                by_line[side_index(comment.side)].indices.push(index);
            }

            if comment.text.is_some() {
                by_first[side_index(comment.side)].indices.push(index);
            }
        }

        let first = |index: &usize| comments[*index].text.map(|text| text.first);

        for cursor in &mut by_first {
            cursor.indices.sort_by_key(first);
        }

        Self {
            comments,
            placed: vec![false; comments.len()],
            starts: vec![None; comments.len()],
            by_line,
            by_first,
        }
    }

    fn start(&mut self, under: Under, side: Side, number: LineNumber) {
        let cursor = &mut self.by_first[side_index(side)];

        while let Some(index) = cursor.peek() {
            let Some(text) = self.comments[index].text.filter(|text| text.first <= number) else {
                break;
            };
            if number <= text.last {
                self.starts[index].get_or_insert(under);
            }

            cursor.next += 1;
        }
    }

    fn has_line(&mut self, side: Side, number: LineNumber) -> bool {
        let cursor = &mut self.by_line[side_index(side)];

        while let Some(index) = cursor.peek()
            && self.comments[index].line.is_some_and(|line| line < number)
        {
            cursor.next += 1;
        }

        cursor
            .peek()
            .is_some_and(|index| self.comments[index].line == Some(number))
    }

    fn place_line(&mut self, placements: &mut CommitPlacements, under: Under, side: Side, number: LineNumber) {
        while self.has_line(side, number) {
            let cursor = &mut self.by_line[side_index(side)];
            let index = cursor.indices[cursor.next];
            cursor.next += 1;
            self.place(placements, index, under);
        }
    }

    fn place_without_line(&mut self, placements: &mut CommitPlacements, under: Under) {
        let count = self
            .comments
            .iter()
            .take_while(|comment| comment.line.is_none())
            .count();

        for index in 0..count {
            self.place(placements, index, under);
        }
    }

    fn place_rest(&mut self, placements: &mut CommitPlacements, under: Under) {
        for index in 0..self.comments.len() {
            self.place(placements, index, under);
        }
    }

    fn place(&mut self, placements: &mut CommitPlacements, index: usize, under: Under) {
        if !std::mem::replace(&mut self.placed[index], true) {
            placements.push_comment(self.comments[index].id, self.starts[index].unwrap_or(under), under);
        }
    }
}

fn side_index(side: Side) -> usize {
    match side {
        Side::Old => 0,
        Side::New => 1,
    }
}

impl CommitModel {
    /// The comments on text that attach to entries of this commit (at `index` of its document), grouped by entry index
    /// and sorted by target line.
    fn comments_by_entry<C: PlacedComments>(&self, index: usize, comments: &C) -> HashMap<usize, Vec<EntryComment>> {
        let mut on_entries: HashMap<usize, Vec<EntryComment>> = HashMap::new();
        let changes = self.changes();
        let Some(last) = changes.len().checked_sub(1) else {
            return on_entries;
        };
        // Only the stack and combined documents show comments. Both can identify exact copies of divergent changes.
        let first = self.combined_first().unwrap_or(index);

        for placed in comments.text_comments_within(changes, first) {
            let PlacedTarget {
                id,
                target,
                line,
                outdated,
                range,
            } = placed;
            let (entry, side) = match target {
                CommentTarget::Description { change, .. } if self.description().is_some() && self.change == *change => {
                    (0, Side::New)
                }
                CommentTarget::Text { path, side, .. } if range == (0..=last) => {
                    match self.file_of(range, path) {
                        Some(file) => (self.file_entry(file), *side),
                        None => continue,
                    }
                }
                CommentTarget::Commits
                | CommentTarget::Description { .. }
                | CommentTarget::File { .. }
                | CommentTarget::Directory(_)
                | CommentTarget::Text { .. } => {
                    continue;
                }
            };
            on_entries.entry(entry).or_default().push(EntryComment {
                id,
                side,
                text: target.anchor().filter(|_| !outdated).map(|anchor| {
                    let range = anchor.range();
                    let last = anchor.last_line();

                    CommentedText {
                        side,
                        first: range.start.line,
                        start: range.start.byte,
                        last,
                        end: (range.end.line == last).then_some(range.end.byte),
                    }
                }),
                line,
            });
        }

        for comments in on_entries.values_mut() {
            comments.sort_by_key(|comment| comment.line);
        }

        on_entries
    }
}

#[cfg(test)]
mod tests {
    use jujuba_model::{CommitId, RepoPath, TextPosition};
    use jujuba_review::{Anchor, Body, ChangeRange, Comment, CommentId, CommentTargets, TextLevel, TextVersion};

    use super::*;
    use crate::{
        commits::{CommitDetails, tests::file},
        content::SizeLimits,
    };

    #[derive(Default)]
    struct TestComments {
        revision: Revision,
        revisions: HashMap<ChangeId, Revision>,
        entries: Vec<(Comment, Option<LineNumber>, bool)>,
    }

    impl TestComments {
        fn insert(&mut self, comment: Comment, line: Option<LineNumber>, outdated: bool) {
            let revision = Revision::next();
            self.revision = revision;

            for change in comment.commits.changes() {
                self.revisions.insert(change.clone(), revision);
            }

            self.entries.push((comment, line, outdated));
        }
    }

    impl PlacedComments for TestComments {
        fn all_placement_revision(&self) -> Revision {
            self.revision
        }

        fn placement_revision(&self, change: &ChangeId) -> Option<Revision> {
            self.revisions.get(change).copied()
        }

        fn text_comments_within<'a>(
            &'a self,
            changes: &'a [ChangeId],
            _first: usize,
        ) -> impl Iterator<Item = PlacedTarget<'a>> {
            self.entries
                .iter()
                .filter_map(move |(comment, line, outdated)| {
                    let offset = changes.iter().position(|change| change == comment.commits.newest())?;

                    Some((offset, comment, *line, *outdated))
                })
                .flat_map(|(offset, comment, line, outdated)| {
                    comment
                        .targets
                        .iter()
                        .enumerate()
                        .map(move |(index, target)| PlacedTarget {
                            id: TargetId {
                                comment: comment.id,
                                index,
                            },
                            target,
                            line,
                            outdated,
                            range: offset..=offset,
                        })
                })
        }
    }

    fn make_comment(change: &str, path: &str, side: Side, start: (u32, usize), end: (u32, usize)) -> Comment {
        let range = TextPosition {
            line: LineNumber::new(start.0),
            byte: start.1,
        }..TextPosition {
            line: LineNumber::new(end.0),
            byte: end.1,
        };
        let lines = ["line 1", "line 2", "line 3"];
        let anchor = Anchor::new(
            TextVersion::new(b"v1".as_slice()),
            range,
            lines[(start.0 - 1) as usize..end.0 as usize].iter().copied(),
        )
        .expect("valid anchor");
        Comment {
            id: CommentId::generate(),
            commits: ChangeRange::one(ChangeId::from(change)),
            written_on: CommitId::from("1111111111111111111111111111111111111111"),
            targets: CommentTargets::one(CommentTarget::Text {
                path: RepoPath::new(path),
                side,
                anchor,
                level: TextLevel::Token,
            }),
            body: Body::new("note").expect("valid body"),
            yanked: false,
        }
    }

    #[test]
    fn reorder_with_same_keys_updates_comment_commit_indices() {
        let change_a = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let change_b = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let commit_a = CommitModel::new(
            ChangeId::from(change_a),
            "a\n",
            CommitDetails::default(),
            vec![file("a.rs", b"old\n", b"new\n")],
            SizeLimits::default(),
        );
        let commit_b = CommitModel::new(
            ChangeId::from(change_b),
            "b\n",
            CommitDetails::default(),
            vec![file("b.rs", b"old\n", b"new\n")],
            SizeLimits::default(),
        );

        let mut comments = TestComments::default();
        let comment_a = make_comment(change_a, "a.rs", Side::New, (1, 0), (1, 3));
        let comment_b = make_comment(change_b, "b.rs", Side::New, (1, 0), (1, 3));
        comments.insert(comment_a.clone(), Some(LineNumber::new(1)), false);
        comments.insert(comment_b.clone(), Some(LineNumber::new(1)), false);

        let id_a = TargetId {
            comment: comment_a.id,
            index: 0,
        };
        let id_b = TargetId {
            comment: comment_b.id,
            index: 0,
        };

        let mut commits = vec![commit_a, commit_b];
        let mut placements = CommentPlacements::default();
        assert!(placements.update(&commits, Some(&comments)));
        assert_eq!(placements.slot_of(id_a), Some((0, 0)));
        assert_eq!(placements.slot_of(id_b), Some((1, 0)));

        // Reorder [A, B] -> [B, A] with identical commit and comment revisions.
        commits.swap(0, 1);
        assert!(placements.update(&commits, Some(&comments)));
        assert_eq!(placements.slot_of(id_b), Some((0, 0)));
        assert_eq!(placements.slot_of(id_a), Some((1, 0)));
        assert_eq!(placements.comment(0, 0).id, id_b);
        assert_eq!(placements.comment(1, 0).id, id_a);
    }

    #[test]
    fn commented_bytes_spans_multiline_and_skips_outdated() {
        let change = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let commit = CommitModel::new(
            ChangeId::from(change),
            "a\n",
            CommitDetails::default(),
            vec![file("a.rs", b"line 1\nline 2\nline 3\n", b"line 1\nLINE 2\nline 3\n")],
            SizeLimits::default(),
        );

        let mut comments = TestComments::default();
        let active = make_comment(change, "a.rs", Side::New, (1, 2), (2, 4));
        let outdated = make_comment(change, "a.rs", Side::New, (2, 0), (2, 6));
        comments.insert(active, Some(LineNumber::new(2)), false);
        comments.insert(outdated, Some(LineNumber::new(2)), true);

        let mut placements = CommentPlacements::default();
        placements.update(&[commit], Some(&comments));

        let line1: Vec<_> = placements
            .commented_bytes(0, 1, Side::New, LineNumber::new(1), 6)
            .collect();
        let line2: Vec<_> = placements
            .commented_bytes(0, 1, Side::New, LineNumber::new(2), 6)
            .collect();
        assert_eq!(line1, std::slice::from_ref(&(2..6)));
        assert_eq!(line2, std::slice::from_ref(&(0..4)));
    }
}
