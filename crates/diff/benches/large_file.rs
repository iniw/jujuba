//! Times the line diff and the word diff of large files with changes of different shapes, and counts their
//! allocations.

use std::sync::Arc;

use divan::{AllocProfiler, Bencher};
use jujuba_diff::FileDiff;
use strum::VariantArray;

#[global_allocator]
static ALLOCATOR: AllocProfiler = AllocProfiler::system();

fn main() {
    divan::main();
}

/// A pair of texts to diff. All inputs are the same in every run.
#[derive(Clone, Copy, Debug, strum::Display, VariantArray)]
enum Input {
    /// The lines that both texts share at their start and end, which the line diff skips.
    #[strum(to_string = "50,000 lines, one changed")]
    OneLineChanged,

    /// Evenly spread changes, on which the histogram algorithm takes quadratic time, so the line diff uses Myers'.
    #[strum(to_string = "50,000 lines, every 10th changed")]
    EveryTenthLineChanged,

    /// The same as `EveryTenthLineChanged`, with five times as many changes.
    #[strum(to_string = "50,000 lines, every 2nd changed")]
    EverySecondLineChanged,

    /// Changes at random places.
    #[strum(to_string = "50,000 lines, 1 in 10 changed at random")]
    RandomLinesChanged,

    /// Changes of 20 lines, which the word mode pairs by searching the best pairing.
    #[strum(to_string = "50,000 lines, 200 runs of 20 changed")]
    RunsOfLinesChanged,

    /// A line that occurs between all others, which is the case that imara-diff 0.2.0's Myers algorithm took
    /// quadratic time on.
    #[strum(to_string = "50,000 lines, blank between, others changed")]
    BlankLinesBetweenChanges,

    /// A block of lines that repeats, which gives the line diff many equally good alignments.
    #[strum(to_string = "5,000 blocks of 10 lines, 1,000 lines removed")]
    RepeatedBlocks,

    /// Lines that moved, which Myers' algorithm diffs slowly and the histogram algorithm quickly.
    #[strum(to_string = "50,000 lines, halves swapped")]
    HalvesSwapped,

    /// Lines whose text stays the same, which the word mode skips as a common prefix of each pair.
    #[strum(to_string = "50,000 lines, CRLF replaced by LF")]
    CrlfReplacedByLf,

    /// Changed lines without words, which the search for the best pairing compares for free.
    #[strum(to_string = "20,000 whitespace lines, all changed")]
    WhitespaceLinesChanged,

    /// Non-ASCII text, which the word mode splits into grapheme clusters.
    #[strum(to_string = "50,000 non-ASCII lines, every 2nd changed")]
    NonAsciiLinesChanged,

    /// A long line with one change, whose common prefix and suffix the word mode skips.
    #[strum(to_string = "one line of 1.3 MB, one word changed")]
    OneWordOfALongLineChanged,

    /// A long line with changes from start to end, which has too many words for the word diff.
    #[strum(to_string = "one line of 1.3 MB, every 1,000th word changed")]
    ScatteredWordsOfALongLineChanged,
}

impl Input {
    fn texts(self) -> (Arc<str>, Arc<str>) {
        let line = |n: u32| format!("    let value_{n} = compute({n}, \"some text\");\n");
        let changed_line = |n: u32| format!("    let value_{n} = compute({n}, \"other text\");\n");
        let lines = |changed: &dyn Fn(u32) -> bool| {
            (0..50_000)
                .map(|n| if changed(n) { changed_line(n) } else { line(n) })
                .collect::<String>()
        };
        let numbers = |changed: &dyn Fn(u32) -> bool| {
            (0..200_000)
                .map(|n| {
                    if changed(n) {
                        "changed,".to_owned()
                    } else {
                        format!("{n},")
                    }
                })
                .collect::<String>()
        };

        let (old, new) = match self {
            Self::OneLineChanged => (lines(&|_| false), lines(&|n| n == 25_000)),
            Self::EveryTenthLineChanged => (lines(&|_| false), lines(&|n| n.is_multiple_of(10))),
            Self::EverySecondLineChanged => (lines(&|_| false), lines(&|n| n.is_multiple_of(2))),
            // A fixed pseudo-random choice of about one line in ten.
            Self::RandomLinesChanged => (
                lines(&|_| false),
                lines(&|n| n.wrapping_mul(2_654_435_761).is_multiple_of(10)),
            ),
            Self::RunsOfLinesChanged => (lines(&|_| false), lines(&|n| n % 250 < 20)),
            Self::BlankLinesBetweenChanges => {
                let text = |line: &dyn Fn(u32) -> String| (0..25_000).map(|n| line(n) + "\n").collect::<String>();

                (text(&line), text(&changed_line))
            }
            Self::RepeatedBlocks => {
                let block = (0..10).map(|n| format!("    line {n};\n")).collect::<String>();
                let shorter = block.replacen("    line 5;\n", "", 1);
                let blocks = |n: usize| {
                    if n.is_multiple_of(5) {
                        shorter.as_str()
                    } else {
                        block.as_str()
                    }
                };

                (block.repeat(5000), (0..5000).map(blocks).collect::<String>())
            }
            Self::HalvesSwapped => {
                let old = lines(&|_| false);
                let middle = old
                    .match_indices('\n')
                    .nth(24_999)
                    .map_or(0, |(newline, _)| newline + 1);
                let new = [&old[middle..], &old[..middle]].concat();

                (old, new)
            }
            Self::CrlfReplacedByLf => {
                let new = lines(&|_| false);

                (new.replace('\n', "\r\n"), new)
            }
            Self::WhitespaceLinesChanged => (" \n".repeat(20_000), "  \n".repeat(20_000)),
            Self::NonAsciiLinesChanged => {
                let line = |n: u32| format!("    let café_{n} = déjà_vu({n}, \"naïve\");\n");
                let changed_line = |n: u32| format!("    let café_{n} = déjà_vu({n}, \"blasé\");\n");
                let lines = |changed: &dyn Fn(u32) -> bool| {
                    (0..50_000)
                        .map(|n| if changed(n) { changed_line(n) } else { line(n) })
                        .collect::<String>()
                };

                (lines(&|_| false), lines(&|n| n.is_multiple_of(2)))
            }
            Self::OneWordOfALongLineChanged => (numbers(&|_| false), numbers(&|n| n == 100_000)),
            Self::ScatteredWordsOfALongLineChanged => (numbers(&|_| false), numbers(&|n| n.is_multiple_of(1000))),
        };

        (old.into(), new.into())
    }
}

#[divan::bench(args = Input::VARIANTS)]
fn line_diff(bencher: Bencher, input: &Input) {
    let (old, new) = input.texts();
    bencher.bench(|| FileDiff::new(old.clone(), new.clone()).unwrap());
}

#[divan::bench(args = Input::VARIANTS)]
fn word_highlights(bencher: Bencher, input: &Input) {
    let (old, new) = input.texts();
    let diff = FileDiff::new(old, new).unwrap();
    bencher.bench(|| diff.word_highlights());
}
