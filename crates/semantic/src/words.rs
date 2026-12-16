//! The words of comments and strings, which the search compares when a comment or a string replaces one that
//! resembles it.

use std::ops::Range;

use gix_imara_diff::{Algorithm, Diff, InternedInput};
use itertools::Itertools;
use rustc_hash::FxHashMap;
use xxhash_rust::xxh3::xxh3_64;

use crate::items::{AtomKind, ItemKind, Items, words};
use crate::scope::Changes;
use crate::search::{Side, reset};
use crate::{Budget, Changed, Failure};

/// The words of the comments and strings of a region that the search compared, with how similar the pairs are.
#[derive(Default)]
pub(crate) struct Words {
    /// The range in [`Words::sorted_words`] of the words of each atom, by side and index, unless it has more than
    /// [`Words::MAX_WORDS`].
    atoms: FxHashMap<(Side, u32), Option<Range<usize>>>,

    /// The hash and the length in bytes of each word of the atoms, atom by atom, with the words of each atom sorted.
    sorted_words: Vec<(u64, u32)>,

    /// How similar the atoms at a pair of indices are, if they resemble each other.
    similarities: FxHashMap<(u32, u32), Option<u32>>,
}

impl Words {
    /// The most words of an atom whose words the search compares, and of the part of a pinned atom within one line
    /// change. An atom with more words is highlighted as a whole, and such a part is highlighted as a whole within the
    /// line change. This bounds the time of the word diff of a pair, whose histogram algorithm takes more than linear
    /// time on repeated words.
    const MAX_WORDS: usize = 4096;

    pub(crate) fn clear(&mut self) {
        reset(&mut self.atoms);
        self.sorted_words.clear();
        reset(&mut self.similarities);
    }

    /// How similar the comments or strings at `old_index` in `old` and `new_index` in `new` are, as the percentage of
    /// the bytes of their words that the other one has too, without spaces, if they resemble each other as the word
    /// mode decides it for lines (see [`jujuba_diff::resembles`]).
    pub(crate) fn similarity(
        &mut self,
        old: &Items,
        old_index: u32,
        new: &Items,
        new_index: u32,
        budget: &mut Budget,
    ) -> Result<Option<u32>, Failure> {
        if let Some(&similarity) = self.similarities.get(&(old_index, new_index)) {
            return Ok(similarity);
        }
        let (Some(old_words), Some(new_words)) = (
            self.words(Side::Old, old, old_index, budget)?,
            self.words(Side::New, new, new_index, budget)?,
        ) else {
            self.similarities.insert((old_index, new_index), None);
            return Ok(None);
        };
        budget.spend(old_words.len() + new_words.len())?;

        let (old_words, new_words) = (&self.sorted_words[old_words], &self.sorted_words[new_words]);
        let shared = jujuba_diff::shared_len(old_words, new_words, |(_, len)| len as usize);
        let total = old_words
            .iter()
            .chain(new_words)
            .map(|&(_, len)| len as usize)
            .sum::<usize>();
        // The shared words occur in both atoms, so they make up `2 * shared` of the `total` bytes.
        let similarity = (total > 0 && jujuba_diff::resembles(shared, total)).then(|| (200 * shared / total) as u32);
        self.similarities.insert((old_index, new_index), similarity);

        Ok(similarity)
    }

    /// The range in [`Words::sorted_words`] of the words of the atom at `index` on `side`, which it splits, hashes and
    /// sorts the first time, or `None` when the atom has more than [`Words::MAX_WORDS`].
    fn words(
        &mut self,
        side: Side,
        items: &Items,
        index: u32,
        budget: &mut Budget,
    ) -> Result<Option<Range<usize>>, Failure> {
        if let Some(range) = self.atoms.get(&(side, index)) {
            return Ok(range.clone());
        }

        let text = items.text_of(&items.items[index as usize]);
        budget.spend(text.len())?;
        let start = self.sorted_words.len();
        self.sorted_words.extend(
            words(text)
                .take(Self::MAX_WORDS + 1)
                .map(|word| (xxh3_64(text[word.clone()].as_bytes()), word.len() as u32)),
        );
        let range = if self.sorted_words.len() - start > Self::MAX_WORDS {
            self.sorted_words.truncate(start);

            None
        } else {
            self.sorted_words[start..].sort_unstable();

            Some(start..self.sorted_words.len())
        };
        self.atoms.insert((side, index), range.clone());

        Ok(range)
    }

    /// Diffs the words of the comments or strings at `old_index` in `old` and `new_index` in `new`, which resemble each
    /// other or are pinned to each other, and appends the byte ranges of the words that only one of them has to
    /// `changed`. It diffs only the words within the line changes `line_changes`, one line change at a time, because
    /// the line diff already decided that the lines outside them are the same. Two strings whose words are the same
    /// differ in their spaces, which the semantic mode doesn't highlight, so it highlights the parts of both strings
    /// within the changes instead.
    pub(crate) fn push_changed(
        &mut self,
        (old, old_index): (&Items, u32),
        (new, new_index): (&Items, u32),
        line_changes: &Changes,
        budget: &mut Budget,
        changed: &mut Changed,
    ) -> Result<(), Failure> {
        let (old_item, new_item) = (&old.items[old_index as usize], &new.items[new_index as usize]);
        let (old_bytes, new_bytes) = (old_item.byte_range(), new_item.byte_range());
        let (old_count, new_count) = (changed.old.len(), changed.new.len());

        for index in line_changes.touching(&old_bytes, &new_bytes) {
            let change = line_changes.get(index);
            let within = |bytes: &Range<usize>, change: &Range<usize>| {
                let start = bytes.start.max(change.start);

                start..bytes.end.min(change.end).max(start)
            };
            let (old_part, new_part) = (within(&old_bytes, &change.old), within(&new_bytes, &change.new));
            let (old_text, new_text) = (old.text_at(&old_part), new.text_at(&new_part));
            let old_words = words(old_text).take(Self::MAX_WORDS + 1).collect_vec();
            let new_words = words(new_text).take(Self::MAX_WORDS + 1).collect_vec();
            budget.spend(old_words.len() + new_words.len())?;
            // A comment or a string pinned to its partner is compared whatever its number of words, so a line change
            // with more words than the limit is highlighted as a whole within the two atoms.
            if old_words.len() > Self::MAX_WORDS || new_words.len() > Self::MAX_WORDS {
                changed.old.extend((!old_part.is_empty()).then(|| old_part.clone()));
                changed.new.extend((!new_part.is_empty()).then(|| new_part.clone()));
                continue;
            }

            let mut input = InternedInput::default();
            input.update_before(old_words.iter().map(|word| &old_text[word.clone()]));
            input.update_after(new_words.iter().map(|word| &new_text[word.clone()]));
            let mut diff = Diff::compute(Algorithm::Histogram, &input);
            diff.postprocess_no_heuristic(&input);

            let shifted = |start: usize, word: &Range<usize>| start + word.start..start + word.end;
            changed.old.extend(
                (0..)
                    .zip(&old_words)
                    .filter(|&(index, _)| diff.is_removed(index))
                    .map(|(_, range)| shifted(old_part.start, range)),
            );
            changed.new.extend(
                (0..)
                    .zip(&new_words)
                    .filter(|&(index, _)| diff.is_added(index))
                    .map(|(_, range)| shifted(new_part.start, range)),
            );
        }

        if old_item.kind == ItemKind::Atom(AtomKind::String)
            && changed.old.len() == old_count
            && changed.new.len() == new_count
        {
            changed.old.extend(line_changes.within(Side::Old, old_bytes));
            changed.new.extend(line_changes.within(Side::New, new_bytes));
        }

        Ok(())
    }
}
