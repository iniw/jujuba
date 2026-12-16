//! The logical row layout of the diff pane: the items that each commit shows, with the rows that they take, and where
//! each node of the review tree is among them. Each commit has a layout of its own, cached by its inputs and kept
//! until the commit, its comments, or the split mode changes, so an update lays out only the commits that changed.

use std::{collections::HashMap, iter, ops::Range};

use itertools::Either;
use jujuba_model::{ChangeId, HunkId};
use jujuba_outline::{Level, Node};

use crate::{
    app::{
        SplitMode,
        comments::{Comments, MAX_INLINE_LINES, TargetId},
        placement::{CommentPlacements, CommitPlacements, PlacedComment, Under},
    },
    commits::{CommitModel, DescriptionModel, DiffState, FileModel, FileStatus, Revision},
    content::{DiffShape, HunkShape, ShapeBody, TextShape},
};

/// The logical row layouts of the commits of a document, with the row where each starts.
#[derive(Default)]
pub struct Layout {
    commits: Vec<CommitLayout>,

    /// How the hunks arrange the old and new lines.
    split: SplitMode,

    /// The first row of each commit, followed by the number of rows of the document.
    tops: Vec<u32>,

    /// Bumps whenever [`Layout::update`] rebuilds commits or changes row offsets.
    revision: Revision,

    /// Layouts that no commit uses anymore, whose memory the next layouts reuse.
    spare: Vec<CommitLayout>,
}

impl Layout {
    /// Lays out the commits whose model, comments, or split mode changed since the last layout, keeping the others,
    /// placing comments according to `placements` and arranging hunks according to `split`. Returns whether a layout
    /// or commit order changed.
    pub fn update(
        &mut self,
        commits: &[CommitModel],
        placements: &CommentPlacements,
        comments: Option<&Comments>,
        split: SplitMode,
    ) -> bool {
        self.split = split;
        // A range of several commits shows the comments on the ranges and the commits in it.
        let key = |commit: &CommitModel| {
            let comments = comments.and_then(|comments| match commit.is_combined() {
                false => comments.revision(&commit.change),
                true => Some(comments.all_revision()),
            });

            (Some(commit.revision()), comments, split)
        };
        if self.commits.len() == commits.len()
            && self
                .commits
                .iter()
                .zip(commits)
                .all(|(layout, commit)| layout.key == key(commit))
        {
            return false;
        }

        // Fast path when commits kept their identity order: rebuild only changed commits in place without allocating
        // a temporary `HashMap`.
        if self.commits.len() == commits.len()
            && iter::zip(&self.commits, commits).all(|(layout, commit)| layout.change == commit.change)
        {
            for (index, (layout, commit)) in iter::zip(&mut self.commits, commits).enumerate() {
                let new_key = key(commit);
                if layout.key != new_key {
                    let placed = placements.commit(index).expect("placements updated before layout");
                    layout.build(commit, placed, comments, new_key);
                }
            }
        } else {
            let mut old: HashMap<_, CommitLayout> = self.commits.drain(..).map(|layout| (layout.key, layout)).collect();

            for (index, commit) in commits.iter().enumerate() {
                let new_key = key(commit);
                let layout = old.remove(&new_key).unwrap_or_else(|| {
                    let mut layout = self.spare.pop().unwrap_or_default();
                    let placed = placements.commit(index).expect("placements updated before layout");
                    layout.build(commit, placed, comments, new_key);

                    layout
                });
                self.commits.push(layout);
            }

            self.spare.extend(old.into_values());
            // A few spare layouts are enough for the commits that an update changes.
            self.spare.truncate(4);
        }

        // Any pass past the early-exit check changed keys, count, or commit order, so rebuild cumulative row offsets.
        self.tops.clear();
        let mut top = 0;
        for layout in &self.commits {
            self.tops.push(top);
            top += layout.height();
        }
        self.tops.push(top);
        self.revision = Revision::next();

        true
    }

    /// Revision that bumps whenever [`Layout::update`] rebuilds commits or shifts row offsets.
    pub fn revision(&self) -> Revision {
        self.revision
    }

    /// How the hunks arrange the old and new lines in this layout.
    pub fn split(&self) -> SplitMode {
        self.split
    }

    /// Whether the hunks of `file` show side by side, as [`FileModel::splits`] decides.
    pub fn splits(&self, file: &FileModel) -> bool {
        file.splits(self.split)
    }

    /// The number of rows of the document.
    pub fn height(&self) -> u32 {
        self.tops.last().copied().unwrap_or(0)
    }

    /// What the row `row` shows, if the document has that row.
    pub fn row(&self, row: u32) -> Option<Row> {
        let commit = self.tops.partition_point(|&top| top <= row).checked_sub(1)?;
        let layout = self.commits.get(commit)?;
        let row = row - self.tops[commit];
        if row >= layout.height() {
            return None;
        }

        let item = layout.tops.partition_point(|&top| top <= row) - 1;

        Some(Row {
            commit,
            item: layout.items[item],
            offset: row - layout.tops[item],
        })
    }

    /// The rows of `entry`, an entry of the tree, after the row that starts it, which the diff pane leaves out while it
    /// shows the entry alone, as its header names the entry.
    pub fn rows_after_start(&self, entry: Node<'_, HunkId>) -> Range<u32> {
        let rows = self.rows_of(entry);
        // The row that starts an entry is one row high.
        (rows.start + 1).min(rows.end)..rows.end
    }

    /// The rows that show `node`: a commit with its description and files, an entry with its hunks, a hunk with its
    /// header, if it has one, and its rows, or the row of a line or of a token.
    pub fn rows_of(&self, node: Node<'_, HunkId>) -> Range<u32> {
        let rows = || {
            let commit = node.ancestor(Level::Commit)?.index_in_parent();
            let layout = self.commits.get(commit)?;
            let top = self.tops[commit];
            let shift = |rows: Range<u32>| top + rows.start..top + rows.end;
            if node.level() == Level::Commit {
                return Some(top..top + layout.height());
            }

            let entry = layout.entries.get(node.ancestor(Level::Entry)?.index_in_parent())?;
            if node.level() == Level::Entry {
                return Some(shift(layout.rows(entry.items.clone())));
            }

            let hunk = layout
                .hunks
                .get(entry.hunks.start + node.ancestor(Level::Hunk)?.index_in_parent())?;
            if node.level() == Level::Hunk {
                return Some(shift(layout.rows(hunk.items.clone())));
            }

            let line = node.ancestor(Level::Line)?.index_in_parent();
            let row = layout.commit_row(hunk.items.clone(), *layout.line_rows[hunk.lines.clone()].get(line)?)?;

            Some(top + row..top + row + 1)
        };

        match node.level() {
            Level::Root => 0..self.height(),
            _ => rows().unwrap_or(0..0),
        }
    }

    /// The lines on the left and on the right of the row at `row` of the rows of the hunk at `hunk` of the file at
    /// `file` of the commit at `commit`. Inline, both are the line at that index.
    pub fn lines_of_row(&self, commit: usize, file: usize, hunk: usize, row: u32) -> [Option<u32>; 2] {
        let lines = self.commits.get(commit).and_then(|layout| {
            let entry = layout.file_entry(file);
            let hunk = layout.hunks.get(layout.entries.get(entry)?.hunks.start + hunk)?;
            let rows = &layout.row_lines[hunk.rows.clone()];

            rows.get(row as usize).copied()
        });

        lines.unwrap_or_default()
    }

    /// The layout of the commit at `index`.
    pub fn commit(&self, index: usize) -> Option<&CommitLayout> {
        self.commits.get(index)
    }

    /// The rows of the comment in `slot` of `commit`, if laid out.
    pub fn comment_rows(&self, commit: usize, slot: usize) -> Option<Range<u32>> {
        let layout = self.commits.get(commit)?;
        let &item = layout.comment_items.get(slot)?;
        let rows = layout.rows(item..item + 1);
        let top = self.tops[commit];

        Some(top + rows.start..top + rows.end)
    }
}

/// The layout of one commit.
#[derive(Default)]
pub struct CommitLayout {
    change: ChangeId,

    /// The revisions of the commit and its comments, and the split mode of the layout.
    key: (Option<Revision>, Option<Revision>, SplitMode),

    /// The index among the commit's entries of its first file, after its description if it has one.
    first_file: usize,

    items: Vec<Item>,

    /// The first row of each item within the commit, followed by the number of rows of the commit.
    tops: Vec<u32>,

    /// The items of each entry of the commit, and the range of its hunks in `hunks`.
    entries: Vec<EntrySpan>,

    /// The items, the rows and the lines of each hunk of the commit's description and files, in document order.
    hunks: Vec<HunkSpan>,

    /// The lines on the left and on the right of each row of each hunk of the commit, in document order, so that the
    /// layout finds the nodes of its rows without the commit, which may have changed since the layout was built.
    /// Inline, each line has a row of its own, which shows it on both sides.
    row_lines: Vec<[Option<u32>; 2]>,

    /// The row within its hunk's rows that shows each line of each hunk of the commit, in document order.
    line_rows: Vec<u32>,

    /// The index in `items` of each placed comment, indexed by its slot in [`CommitPlacements::comments`].
    comment_items: Vec<usize>,
}

impl CommitLayout {
    /// The index among the commit's entries of the file at `file` of its files, which come after its description.
    pub fn file_entry(&self, file: usize) -> usize {
        self.first_file + file
    }

    fn height(&self) -> u32 {
        self.tops.last().copied().unwrap_or(0)
    }

    /// The rows of `items` within the commit.
    fn rows(&self, items: Range<usize>) -> Range<u32> {
        self.tops[items.start]..self.tops[items.end]
    }

    /// The row within the commit that shows the row at index `row` of the rows of a hunk, whose items are `items`.
    fn commit_row(&self, items: Range<usize>, row: u32) -> Option<u32> {
        items.into_iter().find_map(|index| match self.items[index] {
            Item::DescriptionLines { start, end, .. } | Item::Rows { start, end, .. }
                if (start..end).contains(&row) =>
            {
                Some(self.tops[index] + row - start)
            }
            Item::DescriptionPlaceholder | Item::Whole { .. } | Item::ModeChange { .. } if row == 0 => {
                Some(self.tops[index])
            }
            _ => None,
        })
    }

    /// Lays out `commit` using its precomputed `placements`, reusing this layout's memory.
    fn build(
        &mut self,
        commit: &CommitModel,
        placements: &CommitPlacements,
        comments: Option<&Comments>,
        key: (Option<Revision>, Option<Revision>, SplitMode),
    ) {
        self.change.clone_from(&commit.change);
        self.key = key;
        self.first_file = commit.first_file_entry();
        self.items.clear();
        self.tops.clear();
        self.entries.clear();
        self.hunks.clear();
        self.row_lines.clear();
        self.line_rows.clear();
        self.comment_items.clear();
        self.comment_items.resize(placements.comments().len(), 0);

        if let Some(description) = commit.description() {
            self.lay_out_description(description, placements, comments);
        }

        for (index, file) in commit.files().iter().enumerate() {
            self.lay_out_file(index, file, placements, comments);
        }

        let end = self
            .tops
            .last()
            .map_or(0, |&top| top + self.items.last().map_or(0, |item| item.height()));
        self.tops.push(end);
    }

    /// Lays out the commit's description, the first entry, with placed comments under their lines.
    fn lay_out_description(
        &mut self,
        description: &DescriptionModel,
        placements: &CommitPlacements,
        comments: Option<&Comments>,
    ) {
        let start = self.items.len();
        let hunks_start = self.hunks.len();
        let count = description.lines.len() as u32;
        self.push(Item::DescriptionHeader);

        if let Some(entry) = placements.entry(0) {
            self.push_comment_slots(placements, comments, entry.before.clone());
        }

        // The lines run in one item, which each comment splits.
        let hunk_start = self.items.len();
        let (first_row, first_line) = (self.row_lines.len(), self.line_rows.len());
        let shown = count.max(1);
        self.row_lines.extend((0..shown).map(|line| [Some(line), Some(line)]));
        self.line_rows.extend(0..shown);

        let line_slots = placements.entry_line_slots(0);
        if count == 0 {
            self.push(Item::DescriptionPlaceholder);
        } else if line_slots.is_empty() {
            self.push(Item::DescriptionLines { start: 0, end: count });
        } else {
            let placed = placements.comments();
            let mut cursor = line_slots.start;
            let mut lines_start = 0;
            for line in 0..count {
                let slots = next_line_slots(placed, &mut cursor, line_slots.end, 0, line);
                if slots.is_empty() {
                    continue;
                }

                self.push(Item::DescriptionLines {
                    start: lines_start,
                    end: line + 1,
                });
                lines_start = line + 1;
                self.push_comment_slots(placements, comments, slots);
            }

            if lines_start < count {
                self.push(Item::DescriptionLines {
                    start: lines_start,
                    end: count,
                });
            }
        }

        self.hunks.push(HunkSpan {
            items: hunk_start..self.items.len(),
            rows: first_row..self.row_lines.len(),
            lines: first_line..self.line_rows.len(),
        });

        if let Some(entry) = placements.entry(0) {
            self.push_comment_slots(placements, comments, entry.after.clone());
        }

        self.entries.push(EntrySpan {
            items: start..self.items.len(),
            hunks: hunks_start..self.hunks.len(),
        });
    }

    /// Lays out the file at index `file_index` of its commit, with placed comments under their lines.
    fn lay_out_file(
        &mut self,
        file_index: usize,
        file: &FileModel,
        placements: &CommitPlacements,
        comments: Option<&Comments>,
    ) {
        let entry = self.file_entry(file_index);
        let start = self.items.len();
        let hunks_start = self.hunks.len();
        self.push(Item::File { file: file_index });

        if let Some(entry_placements) = placements.entry(entry) {
            self.push_comment_slots(placements, comments, entry_placements.before.clone());
        }

        let shape = file.diff.shape();

        match shape.map(|shape| &shape.body) {
            Some(ShapeBody::Text(text)) => {
                let split = file.splits(self.key.2);
                let line_slots = placements.entry_line_slots(entry);
                let placed = placements.comments();
                let mut hunk_cursor = line_slots.start;

                for (hunk_index, hunk) in text.hunks.iter().enumerate() {
                    let hunk_slots = next_hunk_slots(placed, &mut hunk_cursor, line_slots.end, hunk_index);
                    self.lay_out_hunk(
                        file_index, hunk_index, text, hunk, split, placements, hunk_slots, comments,
                    );
                }

                if let Some((hunk, _)) = shape.and_then(DiffShape::mode_hunk) {
                    self.lay_out_single_row_hunk(Item::ModeChange { file: file_index, hunk });
                }
            }
            Some(ShapeBody::Whole { .. }) => {
                self.lay_out_single_row_hunk(Item::Whole { file: file_index });
            }
            None => {
                debug_assert!(matches!(file.diff, DiffState::Pending | DiffState::Failed(_)));
                self.push(Item::DiffPlaceholder { file: file_index });
            }
        }

        if let Some(entry_placements) = placements.entry(entry) {
            self.push_comment_slots(placements, comments, entry_placements.after.clone());
        }

        self.entries.push(EntrySpan {
            items: start..self.items.len(),
            hunks: hunks_start..self.hunks.len(),
        });
    }

    /// Adds a hunk that the review tree needs for navigation and marking, with one row in place of a header and text.
    fn lay_out_single_row_hunk(&mut self, item: Item) {
        let (item_start, row_start, line_start) = (self.items.len(), self.row_lines.len(), self.line_rows.len());
        self.push(item);
        self.row_lines.push([Some(0), Some(0)]);
        self.line_rows.push(0);
        self.hunks.push(HunkSpan {
            items: item_start..self.items.len(),
            rows: row_start..self.row_lines.len(),
            lines: line_start..self.line_rows.len(),
        });
    }

    /// Lays out the hunk at `(file, hunk)` of a commit's files, `hunk` of `text`, side by side if `split` and inline
    /// otherwise, with placed comments in `hunk_slots` under their rows.
    #[allow(clippy::too_many_arguments)]
    fn lay_out_hunk(
        &mut self,
        file: usize,
        hunk_index: usize,
        text: &TextShape,
        hunk: &HunkShape,
        split: bool,
        placements: &CommitPlacements,
        hunk_slots: Range<usize>,
        comments: Option<&Comments>,
    ) {
        let start = self.items.len();
        self.push(Item::Hunk { file, hunk: hunk_index });
        let line_count = hunk.rows.len();

        let (first_row, first_line) = (self.row_lines.len(), self.line_rows.len());
        self.row_lines.extend(if split {
            Either::Left(text.split_rows(hunk).iter().map(|row| [row.left, row.right]))
        } else {
            Either::Right((0..line_count as u32).map(|line| [Some(line), Some(line)]))
        });
        self.line_rows.resize(first_line + line_count, 0);

        for (row, lines) in (0..).zip(&self.row_lines[first_row..]) {
            for &line in lines.iter().flatten() {
                self.line_rows[first_line + line as usize] = row;
            }
        }

        // The rows run in one item, which each comment splits. A comment shows under the row of its line.
        let count = (self.row_lines.len() - first_row) as u32;
        if hunk_slots.is_empty() {
            if count > 0 {
                self.push(Item::Rows {
                    file,
                    hunk: hunk_index,
                    start: 0,
                    end: count,
                });
            }
        } else {
            let placed = placements.comments();
            let mut left_cursor = hunk_slots.start;
            let mut right_cursor = hunk_slots.start;
            let mut item_start = 0;
            for row in 0..count {
                let [left, right] = self.row_lines[first_row + row as usize];
                let left_slots = left.map_or(0..0, |line| {
                    next_line_slots(placed, &mut left_cursor, hunk_slots.end, hunk_index, line)
                });
                let right_slots = if right == left {
                    0..0
                } else {
                    right.map_or(0..0, |line| {
                        next_line_slots(placed, &mut right_cursor, hunk_slots.end, hunk_index, line)
                    })
                };
                if left_slots.is_empty() && right_slots.is_empty() {
                    continue;
                }

                self.push(Item::Rows {
                    file,
                    hunk: hunk_index,
                    start: item_start,
                    end: row + 1,
                });
                item_start = row + 1;

                self.push_comment_slots(placements, comments, left_slots);
                self.push_comment_slots(placements, comments, right_slots);
            }

            if item_start < count {
                self.push(Item::Rows {
                    file,
                    hunk: hunk_index,
                    start: item_start,
                    end: count,
                });
            }
        }

        self.hunks.push(HunkSpan {
            items: start..self.items.len(),
            rows: first_row..self.row_lines.len(),
            lines: first_line..self.line_rows.len(),
        });
    }

    fn push(&mut self, item: Item) {
        let top = self
            .tops
            .last()
            .zip(self.items.last())
            .map_or(0, |(&top, item)| top + item.height());
        self.items.push(item);
        self.tops.push(top);
    }

    fn push_comment_slots(&mut self, placements: &CommitPlacements, comments: Option<&Comments>, slots: Range<usize>) {
        for slot in slots {
            let id = placements.comments()[slot].id;
            let lines = comment_lines(comments, id);
            self.comment_items[slot] = self.items.len();
            self.push(Item::Comment { slot, lines });
        }
    }
}

/// Advances `cursor` through `placed[..end]` (sorted by `(hunk, line)`) to collect all slots belonging to `hunk_index`.
fn next_hunk_slots(placed: &[PlacedComment], cursor: &mut usize, end: usize, hunk_index: usize) -> Range<usize> {
    while *cursor < end && matches!(placed[*cursor].under, Under::Line { hunk, .. } if hunk < hunk_index) {
        *cursor += 1;
    }
    let start = *cursor;
    while *cursor < end && matches!(placed[*cursor].under, Under::Line { hunk, .. } if hunk == hunk_index) {
        *cursor += 1;
    }

    start..*cursor
}

/// Advances `cursor` through `placed[..end]` (sorted by `(hunk, line)`) to collect all slots at `(hunk_index, target)`.
fn next_line_slots(
    placed: &[PlacedComment],
    cursor: &mut usize,
    end: usize,
    hunk_index: usize,
    target: u32,
) -> Range<usize> {
    while *cursor < end
        && matches!(placed[*cursor].under, Under::Line { hunk, line, .. } if (hunk, line) < (hunk_index, target))
    {
        *cursor += 1;
    }
    let start = *cursor;
    while *cursor < end
        && matches!(placed[*cursor].under, Under::Line { hunk, line, .. } if (hunk, line) == (hunk_index, target))
    {
        *cursor += 1;
    }

    start..*cursor
}

/// The number of rows an inline comment takes in the diff pane. A yanked or secondary-target comment folds to one line.
fn comment_lines(comments: Option<&Comments>, id: TargetId) -> u32 {
    let Some(comments) = comments else {
        return 1;
    };
    let Some(comment) = comments.get(id.comment) else {
        return 1;
    };

    match comment.yanked || comments.first_target(comment.id) != Some(id) {
        true => 1,
        false => comment.body.as_ref().lines().count().clamp(1, MAX_INLINE_LINES) as u32,
    }
}

/// One item of the diff pane, which takes one or more rows.
#[derive(Clone, Copy, Debug)]
pub enum Item {
    /// The header of the commit's description.
    DescriptionHeader,

    /// The lines from `start` to `end` of the commit's description.
    DescriptionLines { start: u32, end: u32 },

    /// The one line that shows in place of the description's lines when it shows none, because its text is empty or
    /// an interdiff leaves it unchanged, and which says why.
    DescriptionPlaceholder,

    /// The header of a file.
    File { file: usize },

    /// What stands in for the hunks of a file whose diff isn't ready or failed.
    DiffPlaceholder { file: usize },

    /// The header of a hunk.
    Hunk { file: usize, hunk: usize },

    /// The rows of a hunk from `start` to `end`: its lines inline, or its rows side by side, which show a line on each
    /// side.
    Rows {
        file: usize,
        hunk: usize,
        start: u32,
        end: u32,
    },

    /// The one line of a file without hunks of text, which describes the change.
    Whole { file: usize },

    /// The executable bit change of a file with text hunks.
    ModeChange { file: usize, hunk: usize },

    /// The lines of the comment in the slot `slot` of the commit's placements.
    Comment { slot: usize, lines: u32 },
}

impl Item {
    fn height(self) -> u32 {
        match self {
            Self::DescriptionLines { start, end, .. } | Self::Rows { start, end, .. } => end - start,
            Self::Comment { lines, .. } => lines,
            Self::DescriptionHeader
            | Self::DescriptionPlaceholder
            | Self::File { .. }
            | Self::DiffPlaceholder { .. }
            | Self::Hunk { .. }
            | Self::Whole { .. }
            | Self::ModeChange { .. } => 1,
        }
    }
}

/// What a row of the document shows: the row at `offset` of `item`, in the commit at `commit`.
pub struct Row {
    pub commit: usize,
    pub item: Item,
    pub offset: u32,
}

/// The items of an entry and its hunks.
#[derive(Clone, Debug)]
struct EntrySpan {
    items: Range<usize>,
    hunks: Range<usize>,
}

/// The items of a hunk, and its rows in [`CommitLayout::row_lines`] and its lines in [`CommitLayout::line_rows`].
#[derive(Clone, Debug)]
struct HunkSpan {
    items: Range<usize>,
    rows: Range<usize>,
    lines: Range<usize>,
}

impl FileModel {
    /// Whether the hunks of the file show side by side, where `split` says whether the pane shows hunks side by side.
    /// Auto shows an added or deleted file inline because one half of the pane would be empty.
    fn splits(&self, split: SplitMode) -> bool {
        match split {
            SplitMode::Inline => false,
            SplitMode::Auto => self.status == FileStatus::Modified,
            SplitMode::Split => true,
        }
    }
}
