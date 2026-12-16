//! The words of a line, the byte ranges of the words that changed between removed and added lines, which the word mode
//! highlights, and the changes of the words of changed lines, which comments follow.

use std::cmp::Ordering;
use std::ops::Range;

use gix_imara_diff::{Algorithm, Diff, InternedInput, Interner, Token};
use itertools::{Either, Itertools};
use jujuba_model::{LineNumber, TextChange, TextPosition};
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

use crate::{RowHighlightData, split_line_ending};

/// Returns the byte ranges of the words of `line`, in order. A word is a run of letters, digits and underscores, a
/// run of whitespace, or a single other character, where a character is a grapheme cluster, such as a letter with a
/// combining accent or an emoji sequence, classified by its first code point.
pub fn words(line: &str) -> impl Iterator<Item = Range<usize>> {
    // Every ASCII character is a grapheme cluster of its own, except in `\r\n`, whose characters are both whitespace,
    // so ASCII lines don't need the slower segmentation into grapheme clusters.
    let clusters = if line.is_ascii() {
        Either::Left(
            line.bytes()
                .enumerate()
                .map(|(start, byte)| (start..start + 1, Class::of(byte.into()))),
        )
    } else {
        Either::Right(line.grapheme_indices(true).map(|(start, cluster)| {
            let first = cluster.chars().next().unwrap_or_default();

            (start..start + cluster.len(), Class::of(first))
        }))
    };

    clusters
        .coalesce(|(a, a_class), (b, b_class)| {
            if a_class == b_class && a_class != Class::Other {
                Ok((a.start..b.end, a_class))
            } else {
                Err(((a, a_class), (b, b_class)))
            }
        })
        .map(|(range, _)| range)
}

/// Returns the length in bytes of the words that two texts share, given the words of each text sorted, and the length
/// of each word, which should be 0 for whitespace. A word that occurs several times counts as often as both texts
/// have it.
pub fn shared_len<T: Ord + Copy>(removed: &[T], added: &[T], word_len: impl Fn(T) -> usize) -> usize {
    let (mut removed, mut added) = (removed, added);
    let mut shared = 0;
    while let (Some(&removed_word), Some(&added_word)) = (removed.first(), added.first()) {
        match removed_word.cmp(&added_word) {
            Ordering::Less => removed = &removed[1..],
            Ordering::Greater => added = &added[1..],
            Ordering::Equal => {
                shared += word_len(removed_word);
                (removed, added) = (&removed[1..], &added[1..]);
            }
        }
    }

    shared
}

/// Whether two texts resemble each other: the words that both texts have make up at least half of the words of the two
/// texts, counted in bytes without whitespace. `shared_len` is the length of the shared words in one text, and
/// `total_len` the length of all words of both texts. The word mode pairs removed and added lines by this rule.
pub fn resembles(shared_len: usize, total_len: usize) -> bool {
    // The shared words occur in both texts, so they make up `2 * shared_len` of the `total_len` bytes, which is at
    // least half of them when `2 * (2 * shared_len) >= total_len`.
    4 * shared_len >= total_len
}

/// Finds the byte ranges of the words that changed between the removed and added lines of the changes of one file,
/// and keeps its buffers from one change to the next.
pub(crate) struct WordDiffer<'a> {
    /// The words of the parts of a pair of lines that differ, which the word diff compares.
    input: InternedInput<&'a str>,

    diff: Diff,

    /// The byte ranges of the words of the part of the removed line of a pair that differs from the added line.
    removed_words: Vec<Range<usize>>,

    /// The byte ranges of the words of the part of the added line of a pair that differs from the removed line.
    added_words: Vec<Range<usize>>,

    /// The words of [`WordDiffer::input`] of the removed line, sorted.
    removed_sorted: Vec<u32>,

    /// The words of [`WordDiffer::input`] of the added line, sorted.
    added_sorted: Vec<u32>,

    /// The search for the best pairing of the lines of each change.
    pairing: Pairing<'a>,

    /// The words that the word diffs may still diff in the file.
    diff_budget: usize,
}

impl<'a> WordDiffer<'a> {
    pub(crate) fn new() -> Self {
        Self {
            input: InternedInput::default(),
            diff: Diff::default(),
            removed_words: Vec::new(),
            added_words: Vec::new(),
            removed_sorted: Vec::new(),
            added_sorted: Vec::new(),
            pairing: Pairing::new(),
            diff_budget: MAX_DIFFED_WORDS_PER_FILE,
        }
    }

    /// Whether the word diffs have diffed as many words as the file allows, so that the remaining lines are
    /// highlighted as a whole.
    pub(crate) fn is_spent(&self) -> bool {
        self.diff_budget == 0
    }

    /// Finds what to highlight in the lines of a change that replaces `removed_count` lines with `added_count` lines.
    /// `line` returns the text of each line of the change, without its line ending: first the removed lines, then the
    /// added lines.
    ///
    /// It pairs each removed line with the added line that most likely replaced it, and diffs the words of each pair.
    /// It appends the changed byte ranges to `changed_ranges`, and the pairs of lines, by the indices of their lines
    /// in the change, to `pairs`. `row_highlights` has one element for each line of the change, which must all be
    /// [`RowHighlightData::WholeLine`], and it sets the elements of the lines that it diffed to the indices of their
    /// ranges in `changed_ranges`.
    pub(crate) fn changed_ranges(
        &mut self,
        removed_count: usize,
        added_count: usize,
        line: &dyn Fn(usize) -> &'a str,
        changed_ranges: &mut Vec<Range<usize>>,
        pairs: &mut Vec<(u32, u32)>,
        row_highlights: &mut [RowHighlightData],
    ) {
        // A change has fewer than 2^32 lines, as the rows of its diff.
        let index = |row: usize| row as u32;
        let mut diff_rows = |this: &mut Self, removed_row: usize, added_row: usize, known_to_resemble: bool| {
            let diffed = this.diff_pair(line(removed_row), line(added_row), known_to_resemble, changed_ranges);
            // A pair of the pairing stays a pair even when its lines have too many words to diff.
            if known_to_resemble || diffed.is_some() {
                pairs.push((index(removed_row), index(added_row)));
            }

            if let Some((removed_ranges, added_ranges)) = diffed {
                row_highlights[removed_row] = RowHighlightData::Ranges(removed_ranges);
                row_highlights[added_row] = RowHighlightData::Ranges(added_ranges);
            }
        };

        if self.pairing.pair(removed_count, added_count, line) {
            for index in 0..self.pairing.pairs.len() {
                let (r, a) = self.pairing.pairs[index];
                diff_rows(self, r as usize, removed_count + a as usize, true);
            }
        } else {
            // Lines at the same position make the pairs, which the word diff checks for resemblance.
            for i in 0..removed_count.min(added_count) {
                if self.is_spent() {
                    break;
                }

                diff_rows(self, i, removed_count + i, false);
            }
        }
    }

    /// Diffs the words of a removed line and an added line, appends the changed byte ranges of both to
    /// `changed_ranges`, and returns the indices of each line's ranges in `changed_ranges`. Returns `None` when the
    /// lines don't resemble each other, as [`Pairing::pair`] defines it, which it only checks unless
    /// `known_to_resemble`, or when they have too many words to diff.
    fn diff_pair(
        &mut self,
        removed: &'a str,
        added: &'a str,
        known_to_resemble: bool,
        changed_ranges: &mut Vec<Range<usize>>,
    ) -> Option<(Range<u32>, Range<u32>)> {
        // The words of the common prefix and suffix are the same in both lines, so only the part between them needs
        // splitting into words and diffing.
        let (prefix_len, suffix_len) = common_affixes(removed, added);
        let removed_middle = &removed[prefix_len..removed.len() - suffix_len];
        let added_middle = &added[prefix_len..added.len() - suffix_len];
        // `changed_ranges` holds at most one range per byte of the two texts, which `FileDiff::new` checks are shorter
        // than 4 GiB together.
        let removed_start = changed_ranges.len() as u32;
        if removed_middle.is_empty() && added_middle.is_empty() {
            return Some((removed_start..removed_start, removed_start..removed_start));
        }

        let max_words = MAX_PAIR_WORDS.min(self.diff_budget);
        self.removed_words.clear();
        self.removed_words.extend(words(removed_middle).take(max_words + 1));
        self.added_words.clear();
        self.added_words
            .extend(words(added_middle).take(max_words + 1 - self.removed_words.len().min(max_words + 1)));
        let word_count = self.removed_words.len() + self.added_words.len();
        if word_count > max_words {
            // Once a pair has more words than the file's budget has left, the word diff stops diffing the file.
            if word_count > self.diff_budget {
                self.diff_budget = 0;
            }
            return None;
        }

        self.diff_budget -= word_count;

        if self.input.interner.num_tokens() > MAX_KEPT_INTERNED_WORDS {
            self.input = InternedInput::default();
        } else {
            self.input.clear();
        }

        self.input
            .update_before(self.removed_words.iter().map(|word| &removed_middle[word.clone()]));
        self.input
            .update_after(self.added_words.iter().map(|word| &added_middle[word.clone()]));
        let input = &self.input;

        if !known_to_resemble {
            let word_len = |token: u32| {
                let word = input.interner[Token(token)];

                if word.starts_with(char::is_whitespace) {
                    0
                } else {
                    word.len()
                }
            };

            for (sorted, tokens) in [
                (&mut self.removed_sorted, &input.before),
                (&mut self.added_sorted, &input.after),
            ] {
                sorted.clear();
                sorted.extend(tokens.iter().map(|token| token.0));
                sorted.sort_unstable();
            }

            // The words of the prefix and the suffix are in both lines, so they count fully as shared.
            let affixes_len =
                non_whitespace_len(&removed[..prefix_len]) + non_whitespace_len(&removed[removed.len() - suffix_len..]);
            let shared = affixes_len + shared_len(&self.removed_sorted, &self.added_sorted, word_len);
            let total = 2 * affixes_len
                + self
                    .removed_sorted
                    .iter()
                    .chain(&self.added_sorted)
                    .map(|&token| word_len(token))
                    .sum::<usize>();
            if !resembles(shared, total) {
                return None;
            }
        }

        self.diff.compute_with(
            Algorithm::Histogram,
            &input.before,
            &input.after,
            input.interner.num_tokens(),
        );
        self.diff.postprocess_no_heuristic(input);

        // imara-diff returns ranges of words, which become the ranges of bytes from the first word's start to the last
        // word's end, counted from the start of the line.
        let byte_range = |words: &[Range<usize>], range: Range<u32>| {
            prefix_len + words[range.start as usize].start..prefix_len + words[range.end as usize - 1].end
        };
        changed_ranges.extend(
            self.diff
                .hunks()
                .filter(|hunk| !hunk.before.is_empty())
                .map(|hunk| byte_range(&self.removed_words, hunk.before)),
        );
        let added_start = changed_ranges.len() as u32;
        changed_ranges.extend(
            self.diff
                .hunks()
                .filter(|hunk| !hunk.after.is_empty())
                .map(|hunk| byte_range(&self.added_words, hunk.after)),
        );

        Some((removed_start..added_start, added_start..changed_ranges.len() as u32))
    }
}

/// Appends to `changes` the changes from `removed` to `added`, word by word, with a line break after each line. Each
/// side holds the lines that a change of lines replaces, with their line endings, and the number of its first line in
/// its text. Returns `false` and appends nothing when the lines have more words than a pair of lines may have, or more
/// than `budget`, the words that the file may still diff, has left. Otherwise, it subtracts their words from `budget`.
pub(crate) fn word_changes(
    removed: (&str, LineNumber),
    added: (&str, LineNumber),
    budget: &mut usize,
    changes: &mut Vec<TextChange>,
) -> bool {
    let max_words = MAX_PAIR_WORDS.min(*budget);
    let Some(removed) = positioned_words(removed, max_words) else {
        return false;
    };
    let Some(added) = positioned_words(added, max_words - removed.len()) else {
        return false;
    };
    *budget -= removed.len() + added.len();

    let mut input = InternedInput::default();
    input.update_before(removed.iter().map(|(word, _)| *word));
    input.update_after(added.iter().map(|(word, _)| *word));
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_no_heuristic(&input);
    // An empty range of words is at the start of the word after it, or after the last word.
    let text = |words: &[(&str, Range<TextPosition>)], range: Range<u32>| {
        let (start, end) = (range.start as usize, range.end as usize);
        if start < end {
            return words[start].1.start..words[end - 1].1.end;
        }

        let position = match words.get(start) {
            Some((_, positions)) => positions.start,
            None => words.last().expect("each line has a line break").1.end,
        };
        position..position
    };
    changes.extend(diff.hunks().map(|hunk| TextChange {
        old: text(&removed, hunk.before),
        new: text(&added, hunk.after),
    }));

    true
}

/// The most words that the word diffs of the pairs of a file may diff together. In a local measurement, lines of random
/// one-letter words that spend this budget take 13 ms.
pub(crate) const MAX_DIFFED_WORDS_PER_FILE: usize = 1 << 16;

/// The kind of a grapheme cluster, which decides which clusters [`words`] joins into one word.
#[derive(Clone, Copy, PartialEq)]
enum Class {
    Alphanumeric,
    Whitespace,
    Other,
}

impl Class {
    /// The class of a cluster whose first code point is `c`.
    fn of(c: char) -> Self {
        if c.is_alphanumeric() || c == '_' {
            Self::Alphanumeric
        } else if c.is_whitespace() {
            Self::Whitespace
        } else {
            Self::Other
        }
    }
}

/// The search for the best pairing of the removed and added lines of a change, with its buffers, which it keeps from
/// one change to the next.
struct Pairing<'a> {
    /// The pairs of a removed and an added line's indices that [`Pairing::pair`] found.
    pairs: Vec<(u32, u32)>,

    /// The words without whitespace of all lines of a change, as numbers.
    words: Interner<&'a str>,

    /// The length in bytes of each word of [`Pairing::words`].
    word_lens: Vec<usize>,

    /// The words without whitespace of each removed line, sorted, as numbers, one line after the other.
    removed_words: Vec<u32>,

    /// The end of each removed line's words in [`Pairing::removed_words`], after a 0 for the start of the first.
    removed_ends: Vec<usize>,

    /// The words without whitespace of each added line, sorted, as numbers, one line after the other.
    added_words: Vec<u32>,

    /// The end of each added line's words in [`Pairing::added_words`], after a 0 for the start of the first.
    added_ends: Vec<usize>,

    /// The length in bytes of the words of each removed line.
    removed_lens: Vec<usize>,

    /// The length in bytes of the words of each added line.
    added_lens: Vec<usize>,

    /// The table of best pairings, where `best[r * (added lines + 1) + a]` is the most bytes that a pairing of the
    /// first `r` removed and the first `a` added lines shares.
    best: Vec<usize>,

    /// The work that the searches may still do in the file.
    budget: usize,
}

impl<'a> Pairing<'a> {
    /// The most cells of the table of the best pairing of a change, which bounds its memory to 8 MiB.
    const MAX_TABLE_CELLS: usize = 1 << 20;

    /// The most work that the searches for the best pairing of a file's changes may do together, which bounds their
    /// time to about 50 ms. A word compared or a cell of a table counts as 1, and a word split and interned as
    /// [`Pairing::SPLIT_WORD_WORK`].
    const MAX_WORK_PER_FILE: usize = 1 << 25;

    /// The work of splitting a line into words and interning one word, compared with comparing two interned words.
    const SPLIT_WORD_WORK: usize = 64;

    fn new() -> Self {
        Self {
            pairs: Vec::new(),
            words: Interner::new(0),
            word_lens: Vec::new(),
            removed_words: Vec::new(),
            removed_ends: Vec::new(),
            added_words: Vec::new(),
            added_ends: Vec::new(),
            removed_lens: Vec::new(),
            added_lens: Vec::new(),
            best: Vec::new(),
            budget: Self::MAX_WORK_PER_FILE,
        }
    }

    /// Pairs removed and added lines that likely replaced each other, keeping their order, into [`Pairing::pairs`]:
    /// in the pairs of a removed and an added line's indices, both indices increase. Returns false when it didn't
    /// search, and leaves it to the caller to pair the lines at the same position and to check that they resemble
    /// each other.
    ///
    /// Two lines resemble each other when the words that both lines have make up at least half of all the words of
    /// the two lines, counted in bytes and without whitespace. Among the pairings of lines that resemble each other
    /// that keep the order, it takes the one with the most shared bytes. That takes time and memory proportional to
    /// the product of the numbers of lines, so it doesn't search when the table of the search would be too large, or
    /// once the file's budget for the searches is spent. It doesn't search a change of one line into one line either.
    fn pair(&mut self, removed_count: usize, added_count: usize, line: &dyn Fn(usize) -> &'a str) -> bool {
        self.pairs.clear();
        // A change without removed or added lines has no pairs, a change of one line into one line needs no search,
        // and the limits rule out a search of some changes.
        removed_count > 0
            && added_count > 0
            && !(removed_count == 1 && added_count == 1)
            && self.search(removed_count, added_count, line)
    }

    /// Searches the best pairing of lines that resemble each other, as [`Pairing::pair`] describes, unless the table
    /// would be too large or the search would spend more than the file's budget. Returns whether it searched.
    fn search(&mut self, removed_count: usize, added_count: usize, line: &dyn Fn(usize) -> &'a str) -> bool {
        let cells = removed_count * added_count;
        if cells > Self::MAX_TABLE_CELLS {
            return false;
        }
        let Some(budget) = self.budget.checked_sub(cells) else {
            return false;
        };
        self.budget = budget;

        if self.words.num_tokens() > MAX_KEPT_INTERNED_WORDS {
            self.words = Interner::new(0);
        } else {
            self.words.clear();
        }

        // Each line's words are sorted, so that the words that two lines share are found by walking both lists once.
        // Splitting stops as soon as it spends the budget, rather than splitting all lines in vain.
        for (lines, words, ends) in [
            (0..removed_count, &mut self.removed_words, &mut self.removed_ends),
            (
                removed_count..removed_count + added_count,
                &mut self.added_words,
                &mut self.added_ends,
            ),
        ] {
            words.clear();
            ends.clear();
            ends.push(0);

            for line in lines.map(line) {
                let start = words.len();

                for word in self::words(line).map(|word| &line[word]) {
                    let Some(budget) = self.budget.checked_sub(Self::SPLIT_WORD_WORK) else {
                        return false;
                    };
                    self.budget = budget;

                    if !word.starts_with(char::is_whitespace) {
                        words.push(self.words.intern(word).0);
                    }
                }

                words[start..].sort_unstable();
                ends.push(words.len());
            }
        }

        // The search walks the words of each removed line once for each added line, and the other way around.
        let compared_words = added_count * self.removed_words.len() + removed_count * self.added_words.len();
        let Some(budget) = self.budget.checked_sub(compared_words) else {
            return false;
        };
        self.budget = budget;

        self.word_lens.clear();
        self.word_lens
            .extend((0..self.words.num_tokens()).map(|word| self.words[Token(word)].len()));
        let word_lens = &self.word_lens;

        for (lens, words, ends) in [
            (&mut self.removed_lens, &self.removed_words, &self.removed_ends),
            (&mut self.added_lens, &self.added_words, &self.added_ends),
        ] {
            lens.clear();
            lens.extend(ends.iter().tuple_windows().map(|(&start, &end)| {
                words[start..end]
                    .iter()
                    .map(|&word| word_lens[word as usize])
                    .sum::<usize>()
            }));
        }

        let (removed_words, removed_ends, removed_lens) = (&self.removed_words, &self.removed_ends, &self.removed_lens);
        let (added_words, added_ends, added_lens) = (&self.added_words, &self.added_ends, &self.added_lens);
        // The length in bytes of the words that both lines have, if the lines resemble each other.
        let resembling_shared_len = |r: usize, a: usize| {
            let shared = shared_len(
                &removed_words[removed_ends[r]..removed_ends[r + 1]],
                &added_words[added_ends[a]..added_ends[a + 1]],
                |word| word_lens[word as usize],
            );

            resembles(shared, removed_lens[r] + added_lens[a]).then_some(shared)
        };

        let width = added_count + 1;
        let best = &mut self.best;
        best.clear();
        best.resize((removed_count + 1) * width, 0);

        for r in 1..=removed_count {
            for a in 1..=added_count {
                let paired =
                    resembling_shared_len(r - 1, a - 1).map_or(0, |shared| best[(r - 1) * width + a - 1] + shared);
                best[r * width + a] = paired.max(best[(r - 1) * width + a]).max(best[r * width + a - 1]);
            }
        }

        // Walk back from all lines to none, along the choices that gave each best value: pairing the last two lines,
        // or leaving the last removed or the last added line without a pair.
        let (mut r, mut a) = (removed_count, added_count);

        while r > 0 && a > 0 {
            let score = best[r * width + a];

            if resembling_shared_len(r - 1, a - 1).is_some_and(|shared| score == best[(r - 1) * width + a - 1] + shared)
            {
                // A change has fewer than 2^32 lines, because a text shorter than 4 GiB has.
                self.pairs.push(((r - 1) as u32, (a - 1) as u32));
                (r, a) = (r - 1, a - 1);
            } else if score == best[(r - 1) * width + a] {
                r -= 1;
            } else {
                a -= 1;
            }
        }

        self.pairs.reverse();

        true
    }
}

/// The words of `lines`, each with its position in the text, and a line break after the words of each line. `lines`
/// holds whole lines with their line endings, from the line `first` of their text on. Returns `None` when there are
/// more than `max_words` words, the line breaks included.
fn positioned_words((lines, first): (&str, LineNumber), max_words: usize) -> Option<Vec<(&str, Range<TextPosition>)>> {
    let words = (first.index()..)
        .zip(lines.split_inclusive('\n'))
        .flat_map(|(index, line)| {
            let text = split_line_ending(line).0;
            let position = move |byte| TextPosition {
                line: LineNumber::from_index(index),
                byte,
            };
            let line_break = position(text.len())..TextPosition::line_start(LineNumber::from_index(index + 1));

            words(text)
                .map(move |word| (&text[word.clone()], position(word.start)..position(word.end)))
                .chain([("\n", line_break)])
        });
    let words = words.take(max_words + 1).collect_vec();

    (words.len() <= max_words).then_some(words)
}

/// Returns the lengths in bytes of the longest prefix and of the longest suffix that two lines share and that end at
/// the boundaries of [`words`] in both lines, or 0 for either when its boundary is more than `MAX_BOUNDARY_STEPS` bytes
/// from the end of the bytes that the lines share. The prefix and the suffix don't overlap.
fn common_affixes(removed: &str, added: &str) -> (usize, usize) {
    /// The most bytes by which the end of the shared prefix or the start of the shared suffix moves to reach a
    /// boundary of words. Whether a run of regional indicators, the code points that make flags, has a boundary takes
    /// time proportional to the run, so more steps would take time quadratic in the length of the line.
    const MAX_BOUNDARY_STEPS: usize = 64;

    let (removed_bytes, added_bytes) = (removed.as_bytes(), added.as_bytes());

    let mut prefix_len = removed_bytes
        .iter()
        .zip(added_bytes)
        .take_while(|(r, a)| r == a)
        .count();
    for step in 0.. {
        if is_word_boundary(removed, prefix_len) && is_word_boundary(added, prefix_len) {
            break;
        }

        prefix_len = if step < MAX_BOUNDARY_STEPS { prefix_len - 1 } else { 0 };
    }

    let mut suffix_len = removed_bytes[prefix_len..]
        .iter()
        .rev()
        .zip(added_bytes[prefix_len..].iter().rev())
        .take_while(|(r, a)| r == a)
        .count();
    for step in 0.. {
        if is_word_boundary(removed, removed.len() - suffix_len) && is_word_boundary(added, added.len() - suffix_len) {
            break;
        }

        suffix_len = if step < MAX_BOUNDARY_STEPS { suffix_len - 1 } else { 0 };
    }

    (prefix_len, suffix_len)
}

/// Whether [`words`] splits `line` at the byte `at`, which is true at the start and the end of the line.
fn is_word_boundary(line: &str, at: usize) -> bool {
    if at == 0 || at == line.len() {
        return true;
    }
    if !line.is_char_boundary(at) {
        return false;
    }

    let (before, after) = (line.as_bytes()[at - 1], line.as_bytes()[at]);
    let (before_class, after_class) = if before.is_ascii() && after.is_ascii() {
        // An ASCII character is a grapheme cluster of its own, except in `\r\n`, whose characters are both whitespace,
        // and after a prepended mark, such as U+0600 ARABIC NUMBER SIGN, which is rare enough to ignore.
        (Class::of(before.into()), Class::of(after.into()))
    } else {
        if !GraphemeCursor::new(at, line.len(), true)
            .is_boundary(line, 0)
            .is_ok_and(|boundary| boundary)
        {
            return false;
        }

        let first_char = |cluster: Option<&str>| cluster.and_then(|cluster| cluster.chars().next()).unwrap_or_default();

        (
            Class::of(first_char(line[..at].graphemes(true).next_back())),
            Class::of(first_char(line[at..].graphemes(true).next())),
        )
    };

    before_class != after_class || before_class == Class::Other
}

/// Returns the length in bytes of the characters of `text` that aren't whitespace. It counts a combining mark after
/// whitespace, which [`words`] puts into a whitespace word, as not whitespace, which is close enough for the
/// resemblance of two lines.
fn non_whitespace_len(text: &str) -> usize {
    text.chars().filter(|c| !c.is_whitespace()).map(char::len_utf8).sum()
}

/// The most words that the two lines of a pair may have between their common prefix and suffix for the word diff to
/// diff them. In a local measurement, two lines of random one-letter words just under this limit take 8 ms.
const MAX_PAIR_WORDS: usize = 50_000;

/// The most words that an interner keeps from one use to the next. Clearing an interner takes time proportional to
/// the capacity of its table, so a table that a long line made larger is dropped instead.
const MAX_KEPT_INTERNED_WORDS: u32 = 1024;
