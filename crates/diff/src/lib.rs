//! Line diffs of text files, split into hunks as `git diff` shows them, and the words that changed within their lines.
//!
//! The hunks and rows of a [`FileDiff`] are the same in every diff mode. A mode only decides what to highlight within
//! the removed and added rows: the line mode highlights whole rows, and the word mode highlights the ranges that
//! [`FileDiff::word_highlights`] returns.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use gix_imara_diff::{Algorithm, Diff, InternedInput};
use itertools::Itertools;
use model::{HunkId, LineNumber, TextChange, TextPosition};
use xxhash_rust::xxh3::Xxh3Default;

use crate::word::{MAX_DIFFED_WORDS_PER_FILE, WordDiffer, word_changes};
pub use crate::word::{resembles, shared_len, words};

mod word;

#[cfg(test)]
mod tests;

/// The diff of two versions of a text file.
#[derive(Clone, Debug)]
pub struct FileDiff {
    old: Arc<str>,
    new: Arc<str>,
    hunks: Vec<HunkData>,

    /// The rows of all hunks, in order.
    rows: Vec<RowData>,

    /// The byte ranges that each line change replaces, in order.
    edits: Vec<EditData>,

    /// The changes of the lines' texts, without their line endings, in order.
    line_changes: Vec<LineChangeData>,

    removed_line_count: u32,
    added_line_count: u32,
}

impl FileDiff {
    /// Diffs the lines of `old` and `new` with the histogram algorithm, splits the changes into hunks as
    /// `git diff --histogram` does, with 3 lines of context, and computes the ID of each hunk. It doesn't look at the
    /// words within the lines, which [`FileDiff::word_highlights`] does for the word mode.
    ///
    /// The diff refers to the lines by byte offsets, so building it from two `Arc<str>` copies no text. Besides the
    /// texts, the diff takes up to about 90 bytes per line of the two texts while it runs, and the diff that it returns
    /// keeps 16 bytes per row of its hunks. In local measurements, the peak memory was 18 times the size of the texts
    /// when every line of two texts of two-byte lines changed, and 2.6 times for lines of 50 bytes.
    ///
    /// # Errors
    ///
    /// [`TooLarge`] if the two texts are 4 GiB or longer together, or if a text has `i32::MAX` lines or more.
    pub fn new(old: impl Into<Arc<str>>, new: impl Into<Arc<str>>) -> Result<Self, TooLarge> {
        Self::with_context(old, new, 3)
    }

    /// Diffs `old` and `new` as [`FileDiff::new`] does, with up to `context_lines` unchanged lines before the first
    /// change of each hunk and after its last change. With `u32::MAX`, a diff with changes has one hunk that shows
    /// every line of the texts.
    ///
    /// # Errors
    ///
    /// [`TooLarge`] if the two texts are 4 GiB or longer together, or if a text has `i32::MAX` lines or more.
    pub fn with_context(
        old: impl Into<Arc<str>>,
        new: impl Into<Arc<str>>,
        context_lines: u32,
    ) -> Result<Self, TooLarge> {
        let (old, new) = (old.into(), new.into());
        let len = old.len() + new.len();
        if u32::try_from(len).is_err() {
            return Err(TooLarge::Bytes { len });
        }

        // A change that comes closer than `context_lines` to the lines that the line diff skips needs context from
        // them, and the indent heuristic may have moved it less far than it would have without the skip. So the line
        // diff then skips fewer lines and runs again, which ends once it skips no lines.
        let mut margin = CommonLines::MIN_MARGIN;
        let (common, old_lines, new_lines, changes) = loop {
            let common = CommonLines::new(&old, &new, margin);
            let old_lines = line_ranges(&old, common.prefix_len..old.len() - common.suffix_len)?;
            let new_lines = line_ranges(&new, common.prefix_len..new.len() - common.suffix_len)?;
            let mut input = InternedInput::default();
            input.reserve(old_lines.len() as u32, new_lines.len() as u32);
            input.update_before(old_lines.iter().map(|range| bytes_of(&old, range)));
            input.update_after(new_lines.iter().map(|range| bytes_of(&new, range)));
            let changes = diff_lines(&input);

            let near_start = common.prefix_len > 0 && changes.first().is_some_and(|c| c.before.start < context_lines);
            let near_end = common.suffix_len > 0
                && changes
                    .last()
                    .is_some_and(|c| old_lines.len() - (c.before.end as usize) < context_lines as usize);

            if !(near_start || near_end) {
                break (common, old_lines, new_lines, changes);
            }

            margin *= 2;
        };
        // The line counts are below `i32::MAX`, as `line_ranges` checks.
        let old_line_count = old_lines.len() as u32;

        // Changes with at most twice the context lines of unchanged lines between them share a hunk, because their
        // context would overlap or touch.
        let groups = changes
            .chunk_by(|a, b| b.before.start - a.before.end <= context_lines.saturating_mul(2))
            .collect_vec();
        let row_count = groups
            .iter()
            .map(|group| {
                let (first, last) = (&group[0], &group[group.len() - 1]);
                let leading = first.before.start.min(context_lines);
                let trailing = (old_line_count - last.before.end).min(context_lines);

                (last.before.end + trailing - (first.before.start - leading)) as usize
                    + group.iter().map(|change| change.after.len()).sum::<usize>()
            })
            .sum();

        // The line numbers in `changes` count from the first line after the lines that `common` skips.
        let line_number = |index: u32| LineNumber::from_index(common.prefix_line_count + index);
        let mut hunks = Vec::with_capacity(groups.len());
        // The hash of each hunk's rows, as step 1 of [`Hunk::id`] describes.
        let mut rows_hashes = Vec::with_capacity(groups.len());
        let mut rows = Vec::with_capacity(row_count);
        for group in groups {
            let (first, last) = (&group[0], &group[group.len() - 1]);
            let leading = first.before.start.min(context_lines);
            let trailing = (old_line_count - last.before.end).min(context_lines);
            let old_range = first.before.start - leading..last.before.end + trailing;
            let new_range = first.after.start - leading..last.after.end + trailing;

            let first_row = rows.len();
            let mut rows_hasher = Xxh3Default::new();
            let (mut next_old_line, mut next_new_line) = (old_range.start, new_range.start);
            // Each change follows the context before it, and the trailing context follows the last change.
            for change in group.iter().map(Some).chain([None]) {
                let context_end = change.map_or(old_range.end, |change| change.before.start);

                for (old_line, new_line) in (next_old_line..context_end).zip(next_new_line..) {
                    hash_line(&mut rows_hasher, b' ', line_at(&new, &new_lines, new_line));
                    rows.push(RowData {
                        kind: RowKind::Context {
                            old: line_number(old_line),
                            new: line_number(new_line),
                        },
                        start: new_lines[new_line as usize].start,
                    });
                }

                let Some(change) = change else { break };
                for old_line in change.before.clone() {
                    hash_line(&mut rows_hasher, b'-', line_at(&old, &old_lines, old_line));
                    rows.push(RowData {
                        kind: RowKind::Removed {
                            old: line_number(old_line),
                        },
                        start: old_lines[old_line as usize].start,
                    });
                }

                for new_line in change.after.clone() {
                    hash_line(&mut rows_hasher, b'+', line_at(&new, &new_lines, new_line));
                    rows.push(RowData {
                        kind: RowKind::Added {
                            new: line_number(new_line),
                        },
                        start: new_lines[new_line as usize].start,
                    });
                }

                (next_old_line, next_new_line) = (change.before.end, change.after.end);
            }

            rows_hashes.push(rows_hasher.digest128());
            hunks.push(HunkData {
                // A placeholder, until the loop below knows how many hunks have the same rows.
                id: 0,
                old_lines: old_range.start + common.prefix_line_count..old_range.end + common.prefix_line_count,
                new_lines: new_range.start + common.prefix_line_count..new_range.end + common.prefix_line_count,
                rows: first_row..rows.len(),
            });
        }

        let mut hunk_counts_by_rows = HashMap::<u128, u64>::new();
        for rows_hash in &rows_hashes {
            *hunk_counts_by_rows.entry(*rows_hash).or_default() += 1;
        }

        let mut earlier_hunks_by_rows = HashMap::<u128, u64>::new();
        for (hunk, rows_hash) in hunks.iter_mut().zip(rows_hashes) {
            let earlier_hunks = earlier_hunks_by_rows.entry(rows_hash).or_default();
            let mut id = Xxh3Default::new();
            id.update(&rows_hash.to_le_bytes());
            id.update(&hunk_counts_by_rows[&rows_hash].to_le_bytes());
            id.update(&earlier_hunks.to_le_bytes());
            *earlier_hunks += 1;
            hunk.id = id.digest128();
        }

        // An empty range of lines starts where the next line starts, or where the lines end.
        let byte_range = |lines: &[Range<u32>], range: &Range<u32>, end: usize| {
            let start = |index: u32| lines.get(index as usize).map_or(end as u32, |line| line.start);

            start(range.start)..start(range.end)
        };
        let edits = changes
            .iter()
            .map(|change| EditData {
                old: byte_range(&old_lines, &change.before, old.len() - common.suffix_len),
                new: byte_range(&new_lines, &change.after, new.len() - common.suffix_len),
            })
            .collect_vec();

        // Lines whose text stays the same, such as lines whose CRLF was replaced by LF, change nothing for the comments
        // that refer to them, so the line diff diffs the lines of each change again without their line endings.
        let old_text = |index: u32| split_line_ending(line_at(&old, &old_lines, index)).0;
        let new_text = |index: u32| split_line_ending(line_at(&new, &new_lines, index)).0;
        let mut line_changes = Vec::new();
        for change in &changes {
            let mut push = |before: Range<u32>, after: Range<u32>| {
                line_changes.push(LineChangeData {
                    old_bytes: byte_range(&old_lines, &before, old.len() - common.suffix_len),
                    new_bytes: byte_range(&new_lines, &after, new.len() - common.suffix_len),
                    old: line_number(before.start)..line_number(before.end),
                    new: line_number(after.start)..line_number(after.end),
                });
            };
            // The lines with the same text at the start and the end of the change need no diff to find.
            let leading = change
                .before
                .clone()
                .zip(change.after.clone())
                .take_while(|&(o, n)| old_text(o) == new_text(n))
                .count() as u32;
            let (before, after) = (
                change.before.start + leading..change.before.end,
                change.after.start + leading..change.after.end,
            );
            let trailing = before
                .clone()
                .rev()
                .zip(after.clone().rev())
                .take_while(|&(o, n)| old_text(o) == new_text(n))
                .count() as u32;
            let (before, after) = (before.start..before.end - trailing, after.start..after.end - trailing);
            // When a side has no line left, or each side has one line left and the two differ, no line keeps its text,
            // so the remaining lines are one change without a diff.
            if before.is_empty() || after.is_empty() || (before.len() == 1 && after.len() == 1) {
                if !(before.is_empty() && after.is_empty()) {
                    push(before, after);
                }
                continue;
            }

            let mut input = InternedInput::default();
            input.update_before(before.clone().map(old_text));
            input.update_after(after.clone().map(new_text));

            for line_change in diff_lines(&input) {
                push(
                    before.start + line_change.before.start..before.start + line_change.before.end,
                    after.start + line_change.after.start..after.start + line_change.after.end,
                );
            }
        }

        Ok(Self {
            removed_line_count: changes.iter().map(|change| change.before.len() as u32).sum(),
            added_line_count: changes.iter().map(|change| change.after.len() as u32).sum(),
            old,
            new,
            hunks,
            rows,
            edits,
            line_changes,
        })
    }

    /// The old text.
    pub fn old_text(&self) -> &str {
        &self.old
    }

    /// The new text.
    pub fn new_text(&self) -> &str {
        &self.new
    }

    /// The hunks, in the order of the file.
    pub fn hunks(&self) -> impl DoubleEndedIterator<Item = Hunk<'_>> + ExactSizeIterator {
        self.hunks.iter().map(|data| Hunk { diff: self, data })
    }

    /// The hunk at `index` in [`FileDiff::hunks`], if there is one.
    pub fn hunk(&self, index: usize) -> Option<Hunk<'_>> {
        self.hunks.get(index).map(|data| Hunk { diff: self, data })
    }

    /// The number of lines of the old text that the new text doesn't have.
    pub fn removed_line_count(&self) -> u32 {
        self.removed_line_count
    }

    /// The number of lines of the new text that the old text doesn't have.
    pub fn added_line_count(&self) -> u32 {
        self.added_line_count
    }

    /// Maps an existing line of the old text to the new text, ignoring line endings. Returns `None` if the line was
    /// removed or rewritten.
    pub fn find_equivalent_line(&self, old: LineNumber) -> Option<LineNumber> {
        let before = self.line_changes.partition_point(|change| change.old.end <= old);
        if self
            .line_changes
            .get(before)
            .is_some_and(|change| change.old.start <= old)
        {
            return None;
        }

        Some(match before.checked_sub(1) {
            Some(index) => {
                let change = &self.line_changes[index];

                LineNumber::from_index(old.index() - change.old.end.index() + change.new.end.index())
            }
            None => old,
        })
    }

    /// The changes from the old text to the new text, in order, which comments follow to the new position of their
    /// text.
    ///
    /// Within the lines that a change replaces, the changes are word by word, with the words that [`words`] splits
    /// each line into and a line break after each line, so that a word that the change keeps, also on another line,
    /// is in no change. The lines of a change with more words than the word diff takes stay one change, which ends at
    /// the start of the line after them. Lines whose text stays the same, such as lines whose CRLF was replaced by LF,
    /// are in no change, although the hunks show them as removed and added.
    pub fn text_changes(&self) -> Vec<TextChange> {
        let mut changes = Vec::new();
        let mut budget = MAX_DIFFED_WORDS_PER_FILE;
        for change in &self.line_changes {
            let (old, new) = (
                bytes_of(&self.old, &change.old_bytes),
                bytes_of(&self.new, &change.new_bytes),
            );
            let found = !old.is_empty()
                && !new.is_empty()
                && word_changes(
                    (old, change.old.start),
                    (new, change.new.start),
                    &mut budget,
                    &mut changes,
                );

            if !found {
                changes.push(TextChange {
                    old: TextPosition::line_start(change.old.start)..TextPosition::line_start(change.old.end),
                    new: TextPosition::line_start(change.new.start)..TextPosition::line_start(change.new.end),
                });
            }
        }

        changes
    }

    /// The byte ranges that each change replaces, in order, which an incremental parser of the old text needs to
    /// parse the new one.
    pub fn edits(&self) -> impl ExactSizeIterator<Item = Edit> + '_ {
        self.edits.iter().map(|edit| Edit {
            old: edit.old.start as usize..edit.old.end as usize,
            new: edit.new.start as usize..edit.new.end as usize,
        })
    }

    /// Finds the words that changed within the removed and added rows, which the word mode highlights. The highlights
    /// take 12 bytes per row of the diff, and the ranges of the changed words.
    ///
    /// Within each change, the word mode pairs removed and added lines, each removed line with the added line that
    /// most likely replaced it, and diffs the [`words`] of each pair.
    pub fn word_highlights(&self) -> Highlights {
        // A removed or added row is highlighted as a whole unless the word diff finds its changed words.
        let mut highlights = Highlights::whole_lines(self);
        let mut word_differ = WordDiffer::new();
        for hunk in &self.hunks {
            if !self.diff_words(hunk, &mut word_differ, &mut highlights) {
                break;
            }
        }

        highlights
    }

    /// Diffs the words of the changes of `hunk` into `highlights`, whose removed and added rows of the hunk must be
    /// highlighted as a whole. Returns `false` once `word_differ` has reached its limits, so that the caller stops.
    fn diff_words<'a>(
        &'a self,
        hunk: &HunkData,
        word_differ: &mut WordDiffer<'a>,
        highlights: &mut Highlights,
    ) -> bool {
        let mut first_row = hunk.rows.start;
        for rows in self.rows[hunk.rows.clone()].chunk_by(|a, b| a.is_context() == b.is_context()) {
            if word_differ.is_spent() {
                return false;
            }

            if !rows[0].is_context() {
                let removed_count = rows
                    .iter()
                    .take_while(|row| matches!(row.kind, RowKind::Removed { .. }))
                    .count();
                let pairs_start = highlights.pairs.len();
                word_differ.changed_ranges(
                    removed_count,
                    rows.len() - removed_count,
                    &|index| split_line_ending(self.line(&rows[index])).0,
                    &mut highlights.changed_ranges,
                    &mut highlights.pairs,
                    &mut highlights.row_highlights[first_row..first_row + rows.len()],
                );
                // The pairs come as indices within the change, and the rows of the diff are counted from the start.
                let offset = u32::try_from(first_row).expect("a diff has fewer than 2^32 rows");

                for (removed, added) in &mut highlights.pairs[pairs_start..] {
                    *removed += offset;
                    *added += offset;
                }
            }

            first_row += rows.len();
        }

        true
    }

    /// The row at `index` in [`FileDiff::rows`].
    fn row(&self, index: usize) -> Row<'_> {
        let data = &self.rows[index];
        let (text, ending) = split_line_ending(self.line(data));

        Row {
            kind: data.kind,
            text,
            ending,
            index,
            start: data.start as usize,
        }
    }

    /// The line of a row, with its line ending.
    fn line(&self, row: &RowData) -> &str {
        let source = match row.kind {
            RowKind::Removed { .. } => &self.old,
            RowKind::Context { .. } | RowKind::Added { .. } => &self.new,
        };

        let rest = &source[row.start as usize..];

        &rest[..memchr::memchr(b'\n', rest.as_bytes()).map_or(rest.len(), |newline| newline + 1)]
    }
}

/// The texts of a diff are too large for it.
#[derive(Debug, thiserror::Error)]
pub enum TooLarge {
    #[error("The texts have {len} bytes together, but a diff takes less than 4 GiB")]
    Bytes { len: usize },

    #[error("A text has {count} lines, but a diff takes fewer than 2^31 - 1 lines")]
    Lines { count: usize },
}

/// A part of a [`FileDiff`]: one or more changes that are close together, with the unchanged lines around them.
#[derive(Clone, Copy, Debug)]
pub struct Hunk<'a> {
    diff: &'a FileDiff,
    data: &'a HunkData,
}

impl<'a> Hunk<'a> {
    /// The ID of the hunk's content.
    ///
    /// It is the 128-bit XXH3 hash, with the default secret and seed, of three numbers:
    ///
    /// 1. The 128-bit XXH3 hash, with the default secret and seed, of all the rows of the hunk, in the order of
    ///    [`Hunk::rows`], as a little-endian `u128`. For each row, it hashes the byte `-` for a removed line, `+` for
    ///    an added line or ` ` for a context line, then the length in bytes of the line, including its line ending,
    ///    as a little-endian `u64`, and then the bytes of the line, including its line ending.
    /// 2. The number of hunks of the file with the same hash from step 1, this one included, as a little-endian
    ///    `u64`.
    /// 3. The number of hunks before this one in the file with the same hash from step 1, as a little-endian `u64`.
    ///
    /// So the ID stays the same when lines outside the hunk change, and changes when a line that the hunk shows
    /// changes, so that a review mark never applies to lines that the user didn't see. That includes a context line
    /// that changed in both texts, for example after a rebase onto a parent that changed it, which makes the hunk need
    /// a new review. Hunks with the same rows differ only by their order. When such a hunk appears or disappears, the
    /// IDs of all hunks with those rows change, so the user reviews those hunks again, rather than a hunk they never
    /// saw counting as reviewed. A change elsewhere in the file can also switch the line diff between the histogram
    /// algorithm and Myers' algorithm, which can align an untouched part of the file differently and give its hunks
    /// other IDs, so that the user reviews them again too. Review marks keep the IDs on disk, so the bytes above must
    /// not change.
    pub fn id(&self) -> HunkId {
        self.data.id
    }

    /// The lines of the old text that the hunk shows, context included. When the hunk only adds lines and has no
    /// context, which happens when the old text is empty, the range is empty and starts at line 1.
    pub fn old_lines(&self) -> Range<LineNumber> {
        LineNumber::from_index(self.data.old_lines.start)..LineNumber::from_index(self.data.old_lines.end)
    }

    /// The lines of the new text that the hunk shows, context included. When the hunk only removes lines and has no
    /// context, which happens when the new text is empty, the range is empty and starts at line 1.
    pub fn new_lines(&self) -> Range<LineNumber> {
        LineNumber::from_index(self.data.new_lines.start)..LineNumber::from_index(self.data.new_lines.end)
    }

    /// The rows of the hunk, in the order of a unified diff: within each change, the removed lines come before the
    /// added lines.
    pub fn rows(&self) -> impl DoubleEndedIterator<Item = Row<'a>> + ExactSizeIterator + use<'a> {
        let diff = self.diff;

        self.data.rows.clone().map(|index| diff.row(index))
    }

    /// The row at `index` in [`Hunk::rows`], if there is one.
    pub fn row(&self, index: usize) -> Option<Row<'a>> {
        self.data.rows.clone().nth(index).map(|index| self.diff.row(index))
    }
}

/// A line that a hunk shows.
#[derive(Clone, Copy, Debug)]
pub struct Row<'a> {
    pub kind: RowKind,

    /// The text of the line, without its line ending.
    pub text: &'a str,

    pub ending: LineEnding,

    /// The index of the row among the rows of all hunks of its diff.
    index: usize,

    /// The byte offset of [`Row::text`] in its text.
    start: usize,
}

impl Row<'_> {
    /// The byte range of [`Row::text`] in the old text for a removed line, and in the new text otherwise.
    pub fn byte_range(&self) -> Range<usize> {
        self.start..self.start + self.text.len()
    }
}

/// Whether a row is unchanged, removed or added, with its line numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    /// A line that both texts have, shown around a change.
    Context { old: LineNumber, new: LineNumber },

    /// A line of the old text that the new text doesn't have.
    Removed { old: LineNumber },

    /// A line of the new text that the old text doesn't have.
    Added { new: LineNumber },
}

/// The characters that end a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    CrLf,

    /// The line is the last one of its text and has no line ending, which `git diff` shows as "\ No newline at end
    /// of file".
    Missing,
}

/// A change of the old text into the new text: the new text has the bytes `new` where the old text has the bytes
/// `old`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    /// The byte range of the removed lines in the old text, or where the added lines go when the change removes none.
    pub old: Range<usize>,

    /// The byte range of the added lines in the new text, or where the removed lines were when the change adds none.
    pub new: Range<usize>,
}

/// What a diff mode highlights within each row of a [`FileDiff`].
#[derive(Clone, Debug)]
pub struct Highlights {
    /// The byte ranges of [`RowHighlight::Ranges`] of all rows, each relative to the start of its row's text.
    changed_ranges: Vec<Range<usize>>,

    /// For each row of the diff, in the order of [`FileDiff::rows`], what to highlight.
    row_highlights: Vec<RowHighlightData>,

    /// The removed and the added row of each pair that the word mode made, by their indices in the rows of the diff.
    pairs: Vec<(u32, u32)>,
}

impl Highlights {
    /// The highlights of the line mode, which highlights every removed and added row as a whole. Another mode starts
    /// from them and [sets](Highlights::set) what it highlights within each row.
    pub fn whole_lines(diff: &FileDiff) -> Self {
        let row_highlights = diff
            .rows
            .iter()
            .map(|row| match row.kind {
                RowKind::Context { .. } => RowHighlightData::Ranges(0..0),
                RowKind::Removed { .. } | RowKind::Added { .. } => RowHighlightData::WholeLine,
            })
            .collect_vec();

        Self {
            changed_ranges: Vec::new(),
            row_highlights,
            pairs: Vec::new(),
        }
    }

    /// The pairs of a removed and an added row that the word mode made, each removed row with the added row that most
    /// likely replaced it, by the indices of the rows among the rows of all hunks of the diff, in the order of the rows
    /// within each change. A row is in one pair at most, and the lines of each pair resemble each other, as
    /// [`resembles`] defines it.
    pub fn pairs(&self) -> impl ExactSizeIterator<Item = (usize, usize)> + '_ {
        self.pairs
            .iter()
            .map(|&(removed, added)| (removed as usize, added as usize))
    }

    /// Sets what these highlights highlight within `row` to `highlight`, in place of what they had for it. The ranges
    /// of [`RowHighlight::Ranges`] must be sorted, must not overlap and must lie within [`Row::text`]. The ranges that
    /// a row had before stay in the buffer of all rows' ranges, so each row should be set once.
    ///
    /// # Panics
    ///
    /// If `row` belongs to a different diff with more rows than the diff of these highlights, or if the highlights
    /// would hold more than `u32::MAX` ranges.
    pub fn set(&mut self, row: &Row, highlight: RowHighlight) {
        self.row_highlights[row.index] = match highlight {
            RowHighlight::WholeLine => RowHighlightData::WholeLine,
            RowHighlight::Ranges(ranges) => {
                debug_assert!(
                    ranges.iter().tuple_windows().all(|(a, b)| a.end <= b.start)
                        && ranges.last().is_none_or(|range| range.end <= row.text.len()),
                    "the ranges {ranges:?} are sorted, don't overlap and lie within the row"
                );
                let index = |len: usize| u32::try_from(len).expect("highlights hold at most `u32::MAX` ranges");
                let start = index(self.changed_ranges.len());
                self.changed_ranges.extend_from_slice(ranges);

                RowHighlightData::Ranges(start..index(self.changed_ranges.len()))
            }
        };
    }

    /// Highlights the removed and added rows of `hunk` as [`FileDiff::word_highlights`] does, in place of what these
    /// highlights had for them. The limits of the word mode for a file apply to the hunk alone, so another mode can
    /// fall back to the word mode for a few hunks without diffing the words of the whole file.
    ///
    /// # Panics
    ///
    /// If `hunk` belongs to a different diff with more rows than the diff of these highlights, or if the highlights
    /// would hold more than `u32::MAX` ranges.
    pub fn set_word_highlights(&mut self, hunk: &Hunk) {
        for (row, data) in self.row_highlights[hunk.data.rows.clone()]
            .iter_mut()
            .zip(&hunk.diff.rows[hunk.data.rows.clone()])
        {
            if !data.is_context() {
                *row = RowHighlightData::WholeLine;
            }
        }

        hunk.diff.diff_words(hunk.data, &mut WordDiffer::new(), self);
    }

    /// What to highlight within `row`.
    ///
    /// # Panics
    ///
    /// If `row` belongs to a different diff with more rows than the diff of these highlights.
    pub fn row(&self, row: &Row) -> RowHighlight<'_> {
        match self.row_highlights[row.index] {
            RowHighlightData::WholeLine => RowHighlight::WholeLine,
            RowHighlightData::Ranges(ref ranges) => {
                RowHighlight::Ranges(&self.changed_ranges[ranges.start as usize..ranges.end as usize])
            }
        }
    }
}

/// What a diff mode highlights within one row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowHighlight<'a> {
    /// The whole text of the row. The word mode highlights a removed or added line as a whole when it paired the line
    /// with no line of the other side, or when it didn't diff the words of the line and its pair, because they have
    /// too many or the file's budget of words is spent.
    WholeLine,

    /// These byte ranges of [`Row::text`], in order. A context row has none. A removed or added row can have none
    /// too, such as a line whose line ending changed, or, in the semantic mode, a line whose tokens didn't change.
    Ranges(&'a [Range<usize>]),
}

/// [`RowHighlight`], with the ranges as indices into [`Highlights::changed_ranges`].
#[derive(Clone, Debug)]
enum RowHighlightData {
    WholeLine,
    Ranges(Range<u32>),
}

/// A hunk, with its rows as a range of [`FileDiff::rows`].
#[derive(Clone, Debug)]
struct HunkData {
    id: HunkId,

    /// The 0-based indices of the old lines that the hunk shows.
    old_lines: Range<u32>,

    /// The 0-based indices of the new lines that the hunk shows.
    new_lines: Range<u32>,

    /// The indices of the hunk's rows in [`FileDiff::rows`].
    rows: Range<usize>,
}

/// A row, with the offset of its line in one of the texts of a [`FileDiff`].
#[derive(Clone, Debug)]
struct RowData {
    kind: RowKind,

    /// The offset of the line in the old text for a removed line and in the new text otherwise. The line ends after
    /// the next `\n`, or at the end of the text.
    start: u32,
}

impl RowData {
    fn is_context(&self) -> bool {
        matches!(self.kind, RowKind::Context { .. })
    }
}

/// [`Edit`], with `u32` offsets.
#[derive(Clone, Debug)]
struct EditData {
    old: Range<u32>,
    new: Range<u32>,
}

/// A change of the texts of lines: the new text has the lines `new` where the old text has the lines `old`.
#[derive(Clone, Debug)]
struct LineChangeData {
    /// The removed lines, or, when the change removes none, an empty range at the old line before which the added
    /// lines go.
    old: Range<LineNumber>,

    /// The added lines, or, when the change adds none, an empty range at the new line where the removed lines were.
    new: Range<LineNumber>,

    /// The bytes of the removed lines in the old text, with their line endings.
    old_bytes: Range<u32>,

    /// The bytes of the added lines in the new text, with their line endings.
    new_bytes: Range<u32>,
}

/// The lines that the line diff skips at the start and at the end of two texts, because both texts have them.
///
/// Skipping them saves hashing every line of a long file in which few lines changed. It keeps a margin of the shared
/// lines next to the lines that differ, because the line diff moves a change up or down over the lines around it, to
/// merge it with other changes or to align it with the indentation, as `git diff` does. Within a run of equal lines
/// longer than the margin, the indent heuristic can still place a change differently than on the whole texts.
struct CommonLines {
    /// The length in bytes of the lines that the line diff skips at the start of both texts.
    prefix_len: usize,

    /// The number of lines that the line diff skips at the start of both texts.
    prefix_line_count: u32,

    /// The length in bytes of the lines that the line diff skips at the end of both texts.
    suffix_len: usize,
}

impl CommonLines {
    /// The fewest shared lines that the line diff keeps next to the lines that differ, which is as far as imara-diff's
    /// indent heuristic moves a change.
    const MIN_MARGIN: usize = 100;

    /// Finds the lines that both texts have at their start and end, except for `margin` lines next to the lines that
    /// differ.
    fn new(old: &str, new: &str, margin: usize) -> Self {
        let (old, new) = (old.as_bytes(), new.as_bytes());
        // Chunks of bytes compare much faster than single bytes, so the bytes are only compared after the last chunk
        // that is the same.
        let prefix = {
            let chunks = old.as_chunks::<64>().0.iter().zip(new.as_chunks::<64>().0);
            let chunks = chunks.take_while(|(old, new)| old == new).count() * 64;

            chunks
                + old[chunks..]
                    .iter()
                    .zip(&new[chunks..])
                    .take_while(|(old, new)| old == new)
                    .count()
        };
        // The newline before the first line of the margin, if the margin doesn't reach the start of the texts.
        let prefix_len = memchr::memrchr_iter(b'\n', &old[..prefix])
            .nth(margin)
            .map_or(0, |newline| newline + 1);

        // The suffix starts after the whole common prefix, so that the two never share bytes.
        let (old_rest, new_rest) = (&old[prefix..], &new[prefix..]);
        let suffix = {
            let chunks = old_rest
                .as_rchunks::<64>()
                .1
                .iter()
                .rev()
                .zip(new_rest.as_rchunks::<64>().1.iter().rev());
            let chunks = chunks.take_while(|(old, new)| old == new).count() * 64;
            let (old_rest, new_rest) = (
                &old_rest[..old_rest.len() - chunks],
                &new_rest[..new_rest.len() - chunks],
            );

            chunks
                + old_rest
                    .iter()
                    .rev()
                    .zip(new_rest.iter().rev())
                    .take_while(|(old, new)| old == new)
                    .count()
        };
        // The newline after the last line of the margin, if the margin doesn't reach the end of the texts.
        let suffix_start = old_rest.len() - suffix;
        let suffix_len = memchr::memchr_iter(b'\n', &old_rest[suffix_start..])
            .nth(margin)
            .map_or(0, |newline| suffix - newline - 1);

        Self {
            prefix_len,
            // A text shorter than 4 GiB has fewer than 2^32 lines.
            prefix_line_count: memchr::memchr_iter(b'\n', &old[..prefix_len]).count() as u32,
            suffix_len,
        }
    }
}

/// Diffs the lines of `input` with the histogram algorithm and imara-diff's indent heuristic, and returns the changes
/// in order.
///
/// The histogram algorithm takes time proportional to the number of changes times the number of lines when the
/// changes are spread evenly over a long text, because after each run of unchanged lines that it picks, it searches
/// the rest of the text again. So a long text is first diffed with Myers' algorithm, which has no such case, to count
/// the changes. When their number times the number of lines exceeds `MAX_HISTOGRAM_WORK`, the line diff keeps the
/// result of Myers' algorithm, which is the default algorithm of `git diff`.
fn diff_lines(input: &InternedInput<&str>) -> Vec<gix_imara_diff::Hunk> {
    /// The most changes times lines that the histogram algorithm may diff, which takes it about 13 ms when the changes
    /// are spread evenly over 50,000 lines.
    const MAX_HISTOGRAM_WORK: u64 = 10_000_000;

    let line_count = (input.before.len() + input.after.len()) as u64;
    // A diff has at most one change more than lines, so a text short enough for this never needs Myers' algorithm.
    if (line_count + 1) * line_count > MAX_HISTOGRAM_WORK {
        let mut myers = Diff::compute(Algorithm::Myers, input);
        if myers.hunks().count() as u64 * line_count > MAX_HISTOGRAM_WORK {
            myers.postprocess_lines(input);
            return myers.hunks().collect_vec();
        }
    }

    let mut histogram = Diff::compute(Algorithm::Histogram, input);
    histogram.postprocess_lines(input);

    histogram.hunks().collect_vec()
}

/// Returns the byte ranges of the lines of `text` within `range`, each with its line ending. `range` must start at
/// the start of a line and end at the end of a line.
///
/// # Errors
///
/// [`TooLarge::Lines`] if `range` has `i32::MAX` lines or more, on which imara-diff panics. It counts the lines before
/// it allocates their ranges, which would take 8 bytes per line.
fn line_ranges(text: &str, range: Range<usize>) -> Result<Vec<Range<u32>>, TooLarge> {
    let bytes = &text.as_bytes()[range.clone()];
    let ends_with_newline = bytes.last().is_none_or(|&byte| byte == b'\n');
    let count = memchr::memchr_iter(b'\n', bytes).count() + usize::from(!ends_with_newline);
    if count >= i32::MAX as usize {
        return Err(TooLarge::Lines { count });
    }

    let mut lines = Vec::with_capacity(count);
    // `FileDiff::new` checks that the texts are shorter than 4 GiB together.
    let mut start = range.start as u32;
    for newline in memchr::memchr_iter(b'\n', bytes) {
        let end = (range.start + newline + 1) as u32;
        lines.push(start..end);
        start = end;
    }

    if !ends_with_newline {
        lines.push(start..range.end as u32);
    }

    Ok(lines)
}

/// Returns the line at `index` of `lines`, the line ranges of `text`.
fn line_at<'a>(text: &'a str, lines: &[Range<u32>], index: u32) -> &'a str {
    bytes_of(text, &lines[index as usize])
}

/// Returns the `bytes` of `text`.
fn bytes_of<'a>(text: &'a str, bytes: &Range<u32>) -> &'a str {
    &text[bytes.start as usize..bytes.end as usize]
}

/// Splits a line, with its line ending, into its text and its line ending.
fn split_line_ending(line: &str) -> (&str, LineEnding) {
    if let Some(text) = line.strip_suffix("\r\n") {
        (text, LineEnding::CrLf)
    } else if let Some(text) = line.strip_suffix('\n') {
        (text, LineEnding::Lf)
    } else {
        (line, LineEnding::Missing)
    }
}

/// Feeds a context (` `), removed (`-`) or added (`+`) line, with its line ending, into the hash of a hunk's rows.
fn hash_line(hasher: &mut Xxh3Default, sign: u8, line: &str) {
    hasher.update(&[sign]);
    hasher.update(&(line.len() as u64).to_le_bytes());
    hasher.update(line.as_bytes());
}
