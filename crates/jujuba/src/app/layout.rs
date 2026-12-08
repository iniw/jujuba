//! The layout of the diff pane: the items that each commit shows, with the rows that they take, and where each node of
//! the review tree is among them. Each commit has a layout of its own, which the app keeps until the commit or its
//! comments change, so an update lays out only the commits that changed.

use std::{collections::HashMap, ops::Range};

use diff::RowKind;
use itertools::{Either, Itertools as _};
use model::{HunkId, LineNumber, Side};
use outline::{Level, Node};
use review::{CommentId, CommentTarget};

use crate::{
    app::{
        SplitMode,
        comments::{Comments, MAX_INLINE_LINES},
    },
    commits::{CommitModel, DescriptionModel, DiffState, FileModel, FileStatus, Revision, index32},
    content::{HunkShape, ShapeBody, TextShape},
};

#[cfg(test)]
mod tests;

/// The layouts of the commits of a document, with the row where each starts.
#[derive(Default)]
pub(crate) struct Layout {
    commits: Vec<CommitLayout>,

    /// How the hunks arrange the old and new lines.
    split: SplitMode,

    /// The first row of each commit, followed by the number of rows of the document.
    tops: Vec<u32>,

    /// The commit and the slot of each comment that the document shows.
    comments: HashMap<CommentId, (u32, u32)>,

    /// Layouts that no commit uses anymore, whose memory the next layouts reuse.
    spare: Vec<CommitLayout>,
}

impl Layout {
    /// Lays out the commits whose model or comments changed since the last layout, and keeps the others, with the
    /// comments under their nodes and the hunks arranged according to `split`. Returns whether a layout changed.
    pub(crate) fn update(&mut self, commits: &[CommitModel], comments: Option<&Comments>, split: SplitMode) -> bool {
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
        let mut old: HashMap<_, CommitLayout> = self.commits.drain(..).map(|layout| (layout.key, layout)).collect();
        let kept = commits.iter().map(|commit| old.remove(&key(commit))).collect_vec();
        let changed = !old.is_empty() || kept.iter().any(Option::is_none);
        self.spare.extend(old.into_values());

        for (index, (commit, layout)) in commits.iter().zip(kept).enumerate() {
            let layout = layout.unwrap_or_else(|| {
                let mut layout = self.spare.pop().unwrap_or_default();
                layout.build(commit, index, comments, key(commit));
                layout
            });
            self.commits.push(layout);
        }
        // A few spare layouts are enough for the commits that an update changes.
        self.spare.truncate(4);

        if changed {
            self.tops.clear();
            let mut top = 0;
            for layout in &self.commits {
                self.tops.push(top);
                top += layout.height();
            }
            self.tops.push(top);

            self.comments.clear();
            for (index, layout) in self.commits.iter().enumerate() {
                for (slot, comment) in layout.comments.iter().enumerate() {
                    self.comments.insert(comment.id, (index32(index), index32(slot)));
                }
            }
        }

        changed
    }

    /// Whether the hunks of `file` show side by side, as [`FileModel::splits`] decides.
    pub(crate) fn splits(&self, file: &FileModel) -> bool {
        file.splits(self.split)
    }

    /// The number of rows of the document.
    pub(crate) fn height(&self) -> u32 {
        self.tops.last().copied().unwrap_or(0)
    }

    /// What the row `row` shows, if the document has that row.
    pub(crate) fn row(&self, row: u32) -> Option<Row> {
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
    pub(crate) fn rows_after_start(&self, entry: Node<'_, HunkId>) -> Range<u32> {
        let rows = self.rows_of(entry);
        // The row that starts an entry is one row high.
        (rows.start + 1).min(rows.end)..rows.end
    }

    /// The rows that show `node`: a commit with its description and files, an entry with its hunks, a hunk with its
    /// header, if it has one, and its rows, or the row of a line or of a token.
    pub(crate) fn rows_of(&self, node: Node<'_, HunkId>) -> Range<u32> {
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
                .get(entry.hunks.start as usize + node.ancestor(Level::Hunk)?.index_in_parent())?;
            if node.level() == Level::Hunk {
                return Some(shift(layout.rows(hunk.items.clone())));
            }
            let line = node.ancestor(Level::Line)?.index_in_parent();
            let lines = hunk.lines.start as usize..hunk.lines.end as usize;
            let row = layout.commit_row(hunk.items.clone(), *layout.line_rows[lines].get(line)?)?;

            Some(top + row..top + row + 1)
        };

        match node.level() {
            Level::Root => 0..self.height(),
            _ => rows().unwrap_or(0..0),
        }
    }

    /// The lines on the left and on the right of the row at `row` of the rows of the hunk at `hunk` of the file at
    /// `file` of the commit at `commit`. Inline, both are the line at that index.
    pub(crate) fn lines_of_row(&self, commit: usize, file: u32, hunk: u32, row: u32) -> [Option<u32>; 2] {
        let lines = self.commits.get(commit).and_then(|layout| {
            let entry = layout.file_entry(file);
            let hunk = layout
                .hunks
                .get((layout.entries.get(entry as usize)?.hunks.start + hunk) as usize)?;
            let rows = &layout.row_lines[hunk.rows.start as usize..hunk.rows.end as usize];
            rows.get(row as usize).copied()
        });

        lines.unwrap_or_default()
    }

    /// The layout of the commit at `index`.
    pub(crate) fn commit(&self, index: usize) -> Option<&CommitLayout> {
        self.commits.get(index)
    }

    /// The comment that the document shows in the slot `slot` of the commit at `commit`.
    pub(crate) fn comment(&self, commit: usize, slot: u32) -> &PlacedComment {
        &self.commits[commit].comments[slot as usize]
    }

    /// The bytes of the line `line` on `side` of the entry at `entry` of the commit at `commit`, which is `len` bytes
    /// long, that the text of the comments shown under the entry's lines covers. A comment whose text changed covers
    /// another version of the line, so it covers none of its bytes. The time doesn't grow with the comments of the
    /// entry whose text is on other lines.
    pub(crate) fn commented_bytes(
        &self,
        commit: usize,
        entry: u32,
        side: Side,
        line: LineNumber,
        len: usize,
    ) -> impl Iterator<Item = Range<usize>> {
        let (texts, longest) = self
            .commits
            .get(commit)
            .and_then(|layout| {
                let entry = layout.entries.get(entry as usize)?;
                let texts = &layout.texts[entry.texts.start as usize..entry.texts.end as usize];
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

    /// The comments that show under the entry at `entry` of the commit at `commit` and under its lines, in the order of
    /// their rows.
    pub(crate) fn entry_comments(&self, commit: usize, entry: usize) -> &[PlacedComment] {
        self.commits.get(commit).map_or(&[], |layout| {
            layout.entries.get(entry).map_or(&[][..], |entry| {
                &layout.comments[entry.comments.start as usize..entry.comments.end as usize]
            })
        })
    }

    /// The commit of the comment `id` and the node that it shows under, if the document shows it.
    pub(crate) fn place_of(&self, id: CommentId) -> Option<(usize, Under)> {
        self.placed(id).map(|(commit, placed)| (commit, placed.under))
    }

    /// The commit of the comment `id` and how it is placed there, if the document shows it.
    pub(crate) fn placed(&self, id: CommentId) -> Option<(usize, &PlacedComment)> {
        let &(commit, slot) = self.comments.get(&id)?;

        Some((commit as usize, self.comment(commit as usize, slot)))
    }

    /// The rows of the comment `id`, if the document shows it.
    pub(crate) fn comment_rows(&self, id: CommentId) -> Option<Range<u32>> {
        let &(commit, slot) = self.comments.get(&id)?;
        let layout = &self.commits[commit as usize];
        let item = layout.comments[slot as usize].item;
        let rows = layout.rows(item..item + 1);
        let top = self.tops[commit as usize];

        Some(top + rows.start..top + rows.end)
    }
}

/// The layout of one commit.
#[derive(Default)]
pub(crate) struct CommitLayout {
    /// The revisions of the commit and its comments, and the split mode of the layout.
    key: (Option<Revision>, Option<Revision>, SplitMode),

    /// The index among the commit's entries of its first file, after its description if it has one.
    first_file: u32,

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

    /// The comments that the commit shows, by their slots in the comment items.
    comments: Vec<PlacedComment>,

    /// The texts of the comments that show under the lines of each entry, in document order, as
    /// [`EntrySpan::texts`] sorts them.
    texts: Vec<CommentedText>,
}

impl CommitLayout {
    /// The index among the commit's entries of the file at `file` of its files, which come after its description.
    pub(crate) fn file_entry(&self, file: u32) -> u32 {
        self.first_file + file
    }

    fn height(&self) -> u32 {
        self.tops.last().copied().unwrap_or(0)
    }

    /// The rows of `items` within the commit.
    fn rows(&self, items: Range<u32>) -> Range<u32> {
        self.tops[items.start as usize]..self.tops[items.end as usize]
    }

    /// The row within the commit that shows the row at index `row` of the rows of a hunk, whose items are `items`.
    fn commit_row(&self, items: Range<u32>, row: u32) -> Option<u32> {
        (items.start..items.end).find_map(|index| match self.items[index as usize] {
            Item::DescriptionLines { start, end, .. } | Item::Rows { start, end, .. }
                if (start..end).contains(&row) =>
            {
                Some(self.tops[index as usize] + row - start)
            }
            Item::DescriptionPlaceholder | Item::Whole { .. } if row == 0 => Some(self.tops[index as usize]),
            _ => None,
        })
    }

    /// Lays out `commit`, the commit at `index` of its document, with the comments that `comments` places in it,
    /// reusing this layout's memory.
    fn build(
        &mut self,
        commit: &CommitModel,
        index: usize,
        comments: Option<&Comments>,
        key: (Option<Revision>, Option<Revision>, SplitMode),
    ) {
        self.key = key;
        self.first_file = index32(commit.first_file_entry());
        self.items.clear();
        self.tops.clear();
        self.entries.clear();
        self.hunks.clear();
        self.row_lines.clear();
        self.line_rows.clear();
        self.comments.clear();
        self.texts.clear();

        let on_entries = comments
            .map(|comments| commit.comments_by_entry(index, comments))
            .unwrap_or_default();
        if let Some(description) = commit.description() {
            self.lay_out_description(description, on_entries.get(&0).map(Vec::as_slice));
        }
        for (index, file) in commit.files().iter().enumerate() {
            let entry = index32(commit.file_entry(index));
            self.lay_out_file(index32(index), file, on_entries.get(&entry).map(Vec::as_slice));
        }

        let end = self
            .tops
            .last()
            .map_or(0, |&top| top + self.items.last().map_or(0, |item| item.height()));
        self.tops.push(end);
    }

    /// Lays out the commit's description, the first entry, with `comments` under the lines that they refer to. Its
    /// lines are those of its one hunk, which has no header, or the one line that stands for a description without
    /// lines.
    fn lay_out_description(&mut self, description: &DescriptionModel, comments: Option<&[InlineComment]>) {
        let start = self.len();
        let hunks_start = index32(self.hunks.len());
        let comments_start = index32(self.comments.len());
        let count = index32(description.lines.len());
        self.push(Item::DescriptionHeader);
        let mut unplaced = UnplacedComments::new(comments);
        unplaced.place_without_line(self, Under::Entry(0));

        // The lines run in one item, which each comment splits.
        let hunk_start = self.len();
        let (first_row, first_line) = (self.row_lines.len(), self.line_rows.len());
        let shown = count.max(1);
        self.row_lines.extend((0..shown).map(|line| [Some(line), Some(line)]));
        self.line_rows.extend(0..shown);
        let mut lines_start = 0;
        for line in 0..count {
            let number = LineNumber::from_index(line);
            let under = Under::Line {
                entry: 0,
                hunk: 0,
                line,
            };
            unplaced.start(under, Side::New, number);
            if unplaced.has_line(Side::New, number) {
                self.push(Item::DescriptionLines {
                    start: lines_start,
                    end: line + 1,
                });
                lines_start = line + 1;
                unplaced.place_line(self, under, Side::New, number);
            }
        }
        if lines_start < count {
            self.push(Item::DescriptionLines {
                start: lines_start,
                end: count,
            });
        }
        if count == 0 {
            self.push(Item::DescriptionPlaceholder);
        }
        self.hunks.push(HunkSpan {
            items: hunk_start..self.len(),
            rows: index32(first_row)..index32(self.row_lines.len()),
            lines: index32(first_line)..index32(self.line_rows.len()),
        });

        unplaced.place_rest(self, Under::Entry(0));
        self.push_entry(start, hunks_start, comments_start, comments);
    }

    /// Lays out the file at index `file_index` of its commit, with `comments` under the lines that they refer to.
    fn lay_out_file(&mut self, file_index: u32, file: &FileModel, comments: Option<&[InlineComment]>) {
        let entry = self.file_entry(file_index);
        let start = self.len();
        let hunks_start = index32(self.hunks.len());
        let comments_start = index32(self.comments.len());
        self.push(Item::File { file: file_index });
        let mut unplaced = UnplacedComments::new(comments);
        unplaced.place_without_line(self, Under::Entry(entry));

        match file.diff.shape().map(|shape| &shape.body) {
            Some(ShapeBody::Text(text)) => {
                let split = file.splits(self.key.2);
                for (hunk_index, hunk) in text.hunks.iter().enumerate() {
                    self.lay_out_hunk(file_index, index32(hunk_index), text, hunk, split, &mut unplaced);
                }
            }
            Some(ShapeBody::Whole { .. }) => {
                let hunk_start = self.len();
                self.push(Item::Whole { file: file_index });
                let (first_row, first_line) = (self.row_lines.len(), self.line_rows.len());
                self.row_lines.push([Some(0), Some(0)]);
                self.line_rows.push(0);
                self.hunks.push(HunkSpan {
                    items: hunk_start..self.len(),
                    rows: index32(first_row)..index32(self.row_lines.len()),
                    lines: index32(first_line)..index32(self.line_rows.len()),
                });
            }
            None => {
                debug_assert!(matches!(file.diff, DiffState::Pending | DiffState::Failed(_)));
                self.push(Item::DiffPlaceholder { file: file_index });
            }
        }

        // The comments on lines that no hunk shows come at the end of the file.
        unplaced.place_rest(self, Under::Entry(entry));
        self.push_entry(start, hunks_start, comments_start, comments);
    }

    /// Lays out the hunk at `(file, hunk)` of a commit's files, `hunk` of `text`, side by side if `split` and inline
    /// otherwise, with the comments of `unplaced` that refer to its lines under their rows.
    fn lay_out_hunk(
        &mut self,
        file: u32,
        hunk_index: u32,
        text: &TextShape,
        hunk: &HunkShape,
        split: bool,
        unplaced: &mut UnplacedComments<'_>,
    ) {
        let start = self.len();
        self.push(Item::Hunk { file, hunk: hunk_index });
        let kinds = text.row_kinds(hunk).collect_vec();

        let (first_row, first_line) = (self.row_lines.len(), self.line_rows.len());
        self.row_lines.extend(if split {
            Either::Left(text.split_rows(hunk).iter().map(|row| [row.left, row.right]))
        } else {
            Either::Right((0..index32(kinds.len())).map(|line| [Some(line), Some(line)]))
        });
        self.line_rows.resize(first_line + kinds.len(), 0);
        for (row, lines) in (0..).zip(&self.row_lines[first_row..]) {
            for &line in lines.iter().flatten() {
                self.line_rows[first_line + line as usize] = row;
            }
        }

        // The number of the line at `line` of the hunk, shown on `side`. A line has a number only on the sides of the
        // versions that have it, so a removed line that shows on both sides inline has none on the new side.
        let number = |side: Side, line: u32| match (side, kinds[line as usize]) {
            (Side::Old, RowKind::Context { old, .. } | RowKind::Removed { old }) => Some(old),
            (Side::New, RowKind::Context { new, .. } | RowKind::Added { new }) => Some(new),
            _ => None,
        };

        // The rows run in one item, which each comment splits. A comment shows under the row of its line, on its side.
        let count = index32(self.row_lines.len() - first_row);
        let entry = self.file_entry(file);
        let mut item_start = 0;
        for row in 0..count {
            let [left, right] = self.row_lines[first_row + row as usize];
            // The lines of the row, each with its side, its number there and the node that it shows as.
            let lines = [left.map(|line| (Side::Old, line)), right.map(|line| (Side::New, line))].map(|side_line| {
                let (side, line) = side_line?;
                let under = Under::Line {
                    entry,
                    hunk: hunk_index,
                    line,
                };
                Some((side, number(side, line)?, under))
            });
            for &(side, number, under) in lines.iter().flatten() {
                unplaced.start(under, side, number);
            }
            if !lines
                .iter()
                .flatten()
                .any(|&(side, number, _)| unplaced.has_line(side, number))
            {
                continue;
            }
            self.push(Item::Rows {
                file,
                hunk: hunk_index,
                start: item_start,
                end: row + 1,
            });
            item_start = row + 1;
            for &(side, number, under) in lines.iter().flatten() {
                unplaced.place_line(self, under, side, number);
            }
        }
        if item_start < count {
            self.push(Item::Rows {
                file,
                hunk: hunk_index,
                start: item_start,
                end: count,
            });
        }

        self.hunks.push(HunkSpan {
            items: start..self.len(),
            rows: index32(first_row)..index32(self.row_lines.len()),
            lines: index32(first_line)..index32(self.line_rows.len()),
        });
    }

    fn len(&self) -> u32 {
        index32(self.items.len())
    }

    /// Adds the entry whose items start at `start`, whose hunks start at `hunks_start` and whose comments, `comments`,
    /// start at the slot `comments_start`, once its items are laid out.
    fn push_entry(&mut self, start: u32, hunks_start: u32, comments_start: u32, comments: Option<&[InlineComment]>) {
        let texts_start = index32(self.texts.len());
        self.texts
            .extend(comments.unwrap_or_default().iter().filter_map(|comment| comment.text));
        self.texts[texts_start as usize..].sort_unstable_by_key(|text| (text.side, text.last));
        let longest_text = self.texts[texts_start as usize..]
            .iter()
            .map(|text| text.last.index() - text.first.index())
            .max()
            .unwrap_or(0);
        self.entries.push(EntrySpan {
            items: start..self.len(),
            hunks: hunks_start..index32(self.hunks.len()),
            comments: comments_start..index32(self.comments.len()),
            texts: texts_start..index32(self.texts.len()),
            longest_text,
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

    /// Adds the items of `comment`, whose text starts at `first` and which shows under `under`.
    fn push_comment(&mut self, comment: &InlineComment, first: Under, under: Under) {
        let slot = index32(self.comments.len());
        self.comments.push(PlacedComment {
            id: comment.id,
            first,
            under,
            item: self.len(),
        });
        self.push(Item::Comment {
            slot,
            lines: comment.lines,
        });
    }
}

/// A comment that a commit shows, and the nodes where its text starts and that it shows under.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PlacedComment {
    pub(crate) id: CommentId,

    /// The first line of the comment's text that the layout shows, or `under` where it shows none.
    pub(crate) first: Under,

    pub(crate) under: Under,
    item: u32,
}

/// The node of a commit that a comment on text shows under: the entry, for a comment at the start of its text or on a
/// line that no hunk shows, or a line.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Under {
    Entry(u32),

    /// A line of a hunk of an entry. `line` is the line's index among the hunk's lines, so side by side it names one
    /// side of a row.
    Line {
        entry: u32,
        hunk: u32,
        line: u32,
    },
}

/// One item of the diff pane, which takes one or more rows.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Item {
    /// The header of the commit's description.
    DescriptionHeader,

    /// The lines from `start` to `end` of the commit's description.
    DescriptionLines { start: u32, end: u32 },

    /// The one line that shows in place of the description's lines when it shows none, because its text is empty or
    /// an interdiff leaves it unchanged, and which says why.
    DescriptionPlaceholder,

    /// The header of a file.
    File { file: u32 },

    /// What stands in for the hunks of a file whose diff isn't ready or failed.
    DiffPlaceholder { file: u32 },

    /// The header of a hunk.
    Hunk { file: u32, hunk: u32 },

    /// The rows of a hunk from `start` to `end`: its lines inline, or its rows side by side, which show a line on each
    /// side.
    Rows { file: u32, hunk: u32, start: u32, end: u32 },

    /// The one line of a file without hunks of text, which describes the change.
    Whole { file: u32 },

    /// The lines of the comment in the slot `slot` of the commit's comments.
    Comment { slot: u32, lines: u32 },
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
            | Self::Whole { .. } => 1,
        }
    }
}

/// What a row of the document shows: the row at `offset` of `item`, in the commit at `commit`.
pub(crate) struct Row {
    pub(crate) commit: usize,
    pub(crate) item: Item,
    pub(crate) offset: u32,
}

/// The items of an entry, its hunks, and its comments.
#[derive(Clone, Debug)]
struct EntrySpan {
    items: Range<u32>,
    hunks: Range<u32>,

    /// The slots of the comments that show under the entry and its lines.
    comments: Range<u32>,

    /// The texts of its comments in [`CommitLayout::texts`], sorted by side and then by the last line, so that the
    /// comments on a line are found by its number.
    texts: Range<u32>,

    /// The most lines that a text of `texts` spans after its first.
    longest_text: u32,
}

/// The items of a hunk, and its rows in [`CommitLayout::row_lines`] and its lines in [`CommitLayout::line_rows`].
#[derive(Clone, Debug)]
struct HunkSpan {
    items: Range<u32>,
    rows: Range<u32>,
    lines: Range<u32>,
}

/// A comment of a commit, with what its layout needs.
#[derive(Clone, Copy, Debug)]
struct InlineComment {
    id: CommentId,

    /// The number of rows that the comment takes.
    lines: u32,

    side: Side,

    /// The comment's text, or `None` where the text isn't known, as for an outdated comment.
    text: Option<CommentedText>,

    /// The line of the comment's side that the comment shows under, or `None` for the start of the text.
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

/// The comments of an entry, sorted by their lines, which the layout places one after the other as it lays out the
/// entry's lines in order. Each side's lines come in the order of their numbers, so a cursor over the comments of each
/// side finds those of a line without looking at the others.
struct UnplacedComments<'a> {
    comments: &'a [InlineComment],
    placed: Vec<bool>,

    /// The first line of each comment's text that the layout shows, once it has.
    starts: Vec<Option<Under>>,

    /// For each side, the indices of the comments on its lines in the order of the lines that they show under, and
    /// the cursor at the first that a later line can place.
    by_line: [Cursor; 2],

    /// For each side, the indices of the comments with a known text in the order of the lines where their texts start,
    /// and the cursor at the first whose start no line passed yet.
    by_first: [Cursor; 2],
}

/// Indices of comments in an order, and the position of the next one.
#[derive(Default)]
struct Cursor {
    indices: Vec<usize>,
    next: usize,
}

impl Cursor {
    /// The index of the comment at the cursor, if there is one.
    fn peek(&self) -> Option<usize> {
        self.indices.get(self.next).copied()
    }
}

impl<'a> UnplacedComments<'a> {
    fn new(comments: Option<&'a [InlineComment]>) -> Self {
        let comments = comments.unwrap_or_default();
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

    /// Records that the layout shows the line `number` of `side` at `under`, where the text of the comments that start
    /// there or before starts, unless an earlier line of their text showed. The lines of a side come in the order of
    /// their numbers.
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

    /// Whether a comment that isn't placed yet shows under the line `number` of `side`. The lines of a side come in
    /// the order of their numbers, and the comments on the lines before stay for the end of the entry.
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

    /// Adds the comments that show under the line `number` of `side`, under `under`.
    fn place_line(&mut self, layout: &mut CommitLayout, under: Under, side: Side, number: LineNumber) {
        while self.has_line(side, number) {
            let cursor = &mut self.by_line[side_index(side)];
            let index = cursor.indices[cursor.next];
            cursor.next += 1;
            self.place(layout, index, under);
        }
    }

    /// Adds the comments that show at the start of the text, under `under`.
    fn place_without_line(&mut self, layout: &mut CommitLayout, under: Under) {
        // The comments without a line come first.
        let count = self
            .comments
            .iter()
            .take_while(|comment| comment.line.is_none())
            .count();
        for index in 0..count {
            self.place(layout, index, under);
        }
    }

    /// Adds the comments that aren't placed yet, under `under`.
    fn place_rest(&mut self, layout: &mut CommitLayout, under: Under) {
        for index in 0..self.comments.len() {
            self.place(layout, index, under);
        }
    }

    /// Adds the comment at `index` under `under`, unless it is placed already.
    fn place(&mut self, layout: &mut CommitLayout, index: usize, under: Under) {
        if !std::mem::replace(&mut self.placed[index], true) {
            layout.push_comment(&self.comments[index], self.starts[index].unwrap_or(under), under);
        }
    }
}

/// The index of `side` among the two sides, in the order of their lines.
fn side_index(side: Side) -> usize {
    match side {
        Side::Old => 0,
        Side::New => 1,
    }
}

impl CommitModel {
    /// The comments on text that the diff pane shows under the lines of each entry of the commit, the commit at `index`
    /// of its document, by the entry's index: the comments on its description, and on the text of its files that are
    /// on the same range of commits as the commit, since another range shows other versions of the file. Each entry's
    /// comments are sorted by the lines that they show under. The comments on commits, files and folders show in the
    /// stack and the files panes instead.
    fn comments_by_entry(&self, index: usize, comments: &Comments) -> HashMap<u32, Vec<InlineComment>> {
        let mut on_entries: HashMap<u32, Vec<InlineComment>> = HashMap::new();
        let changes = self.changes().iter().collect_vec();
        // Only the stack's document and the documents of ranges of several commits show comments, so a commit that
        // isn't a range is at its index in the stack.
        let first = (!self.is_combined()).then_some(index);
        for (comment, place, range) in comments.within(&changes, first, true) {
            let (entry, side) = match &comment.target {
                CommentTarget::Description { change, .. }
                    if self
                        .description()
                        .is_some_and(|description| description.change == *change) =>
                {
                    (0, Side::New)
                }
                CommentTarget::Text { path, side, .. } if range == (0..=changes.len() - 1) => {
                    match self.file_of(&changes[range], path) {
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
            on_entries.entry(index32(entry)).or_default().push(InlineComment {
                id: comment.id,
                // A sent comment folds to one line.
                lines: match comment.sent {
                    true => 1,
                    false => index32(comment.body.as_ref().lines().count().clamp(1, MAX_INLINE_LINES)),
                },
                side,
                text: (comment.target.anchor()).filter(|_| !place.outdated).map(|anchor| {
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
                line: place.line,
            });
        }
        for comments in on_entries.values_mut() {
            comments.sort_by_key(|comment| comment.line);
        }

        on_entries
    }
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
