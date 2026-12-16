use std::fmt::Write as _;
use std::ops::Range;
use std::slice;
use std::sync::Arc;
use std::time::{Duration, Instant};

use itertools::Itertools;
use jujuba_model::{HunkId, LineNumber, TextChange, TextPosition};
use rstest::rstest;
use xxhash_rust::xxh3::xxh3_128;

use crate::{Edit, FileDiff, Highlights, LineEnding, Row, RowHighlight, RowKind, words};

/// Renders the hunks of `diff` as the lines of `git diff -U3`, without the file headers and with the line endings
/// that aren't plain `\n`.
fn unified(diff: &FileDiff) -> Vec<String> {
    let header = |lines: Range<LineNumber>| {
        let (start, end) = (lines.start.get(), lines.end.get());

        match end - start {
            0 => format!("{},0", start - 1),
            1 => format!("{start}"),
            len => format!("{start},{len}"),
        }
    };

    let mut lines = Vec::new();
    for hunk in diff.hunks() {
        lines.push(format!(
            "@@ -{} +{} @@",
            header(hunk.old_lines()),
            header(hunk.new_lines())
        ));

        for row in hunk.rows() {
            lines.push(format!(
                "{}{}{}",
                sign(&row),
                row.text,
                ending(&row).trim_end_matches('\n')
            ));

            if row.ending == LineEnding::Missing {
                lines.push("\\ No newline at end of file".to_owned());
            }
        }
    }

    lines
}

fn sign(row: &Row) -> char {
    match row.kind {
        RowKind::Context { .. } => ' ',
        RowKind::Removed { .. } => '-',
        RowKind::Added { .. } => '+',
    }
}

fn ending(row: &Row) -> &'static str {
    match row.ending {
        LineEnding::Lf => "\n",
        LineEnding::CrLf => "\r\n",
        LineEnding::Missing => "",
    }
}

/// Renders the removed and added rows of `diff` with a sign, and with brackets around what the word mode highlights.
fn word_highlights(diff: &FileDiff) -> Vec<String> {
    marked_rows(diff, &diff.word_highlights())
}

/// Renders the removed and added rows of `diff` with a sign, and with brackets around what `highlights` highlights.
fn marked_rows(diff: &FileDiff, highlights: &Highlights) -> Vec<String> {
    diff.hunks()
        .flat_map(|hunk| hunk.rows())
        .filter(|row| !matches!(row.kind, RowKind::Context { .. }))
        .map(|row| {
            let mut line = sign(&row).to_string();

            match highlights.row(&row) {
                RowHighlight::WholeLine => write!(line, "[{}]", row.text).unwrap(),
                RowHighlight::Ranges(ranges) => {
                    let mut end = 0;
                    for range in ranges {
                        write!(line, "{}[{}]", &row.text[end..range.start], &row.text[range.clone()]).unwrap();
                        end = range.end;
                    }

                    line += &row.text[end..];
                }
            }

            line
        })
        .collect_vec()
}

/// Diffs two texts that aren't too large.
fn file_diff(old: impl Into<Arc<str>>, new: impl Into<Arc<str>>) -> FileDiff {
    FileDiff::new(old, new).unwrap()
}

fn hunk_ids(diff: &FileDiff) -> Vec<HunkId> {
    diff.hunks().map(|hunk| hunk.id()).collect_vec()
}

/// Joins numbered lines, from `first` to `last`, each followed by `\n`.
fn numbered_lines(first: u32, last: u32) -> String {
    (first..=last).map(|n| format!("{n}\n")).collect()
}

/// Returns `numbered_lines(1, count)` with the lines whose number `changed` accepts replaced.
fn changed_lines(count: u32, changed: impl Fn(u32) -> bool) -> String {
    (1..=count)
        .map(|n| {
            if changed(n) {
                format!("changed {n}\n")
            } else {
                format!("{n}\n")
            }
        })
        .collect()
}

/// Joins lines named `prefix` followed by a number, from 0 to `count - 1`, each followed by `\n`.
fn prefixed_lines(prefix: &str, count: u32) -> String {
    (0..count).map(|n| format!("{prefix}{n}\n")).collect()
}

/// A pseudo-random number generator, so that the random texts are the same in every run.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;

        self.0 % n
    }
}

/// Returns a random text of up to `max_lines` lines drawn from `distinct` different lines, in runs of up to `max_run`
/// equal lines, and a copy of it with up to 8 random insertions, removals and replacements of up to `max_run` lines.
fn random_texts(rng: &mut Rng, max_lines: u64, distinct: u64, max_run: u64) -> (String, String) {
    let mut old = Vec::new();
    let line_count = rng.below(max_lines + 1) as usize;

    while old.len() < line_count {
        let line = format!("line {}\n", rng.below(distinct));
        let run = rng.below(max_run) + 1;
        old.extend((0..run).map(|_| line.clone()));
    }

    old.truncate(line_count);

    let mut new = old.clone();
    for _ in 0..rng.below(9) {
        let at = rng.below(new.len() as u64 + 1) as usize;
        let len = (rng.below(max_run) + 1) as usize;
        let line = format!("line {}\n", rng.below(distinct + 1));

        match rng.below(3) {
            0 => drop(new.splice(at..at, (0..len).map(|_| line.clone()))),
            1 => drop(new.drain(at..(at + len).min(new.len()))),
            _ => drop(new.splice(at..(at + len).min(new.len()), [line])),
        }
    }

    (old.concat(), new.concat())
}

/// Returns `line` without its line ending.
fn without_ending(line: &str) -> &str {
    line.strip_suffix("\r\n")
        .or_else(|| line.strip_suffix('\n'))
        .unwrap_or(line)
}

/// Checks that the diff of `old` and `new` keeps these promises:
///
/// - The rows of the hunks turn the old text into the new one, with the line numbers and byte ranges of the lines.
/// - The removed lines of a change come before its added lines.
/// - Each hunk has three lines of context before its first change and after its last change, or as many as the text
///   has.
/// - Changes with more than six unchanged lines between them are in separate hunks.
/// - The edits turn the old text into the new one, and so do the text changes, apart from line endings.
fn check_hunks(old: &str, new: &str) {
    let diff = file_diff(old, new);
    let old_lines = old.split_inclusive('\n').collect_vec();

    let mut rebuilt = String::new();
    let (mut next_old_line, mut next_new_line) = (0, 0);
    let mut previous_change_end = None;
    for hunk in diff.hunks() {
        let start = hunk.old_lines().start.index() as usize;
        rebuilt.extend(old_lines[next_old_line..start].iter().copied());
        next_new_line += start - next_old_line;
        next_old_line = start;

        let signs = hunk.rows().map(|row| sign(&row)).collect::<String>();
        let leading = signs.len() - signs.trim_start_matches(' ').len();
        let trailing = signs.len() - signs.trim_end_matches(' ').len();
        assert!(
            !signs.contains("+-"),
            "an added line comes before a removed line: {signs:?}"
        );
        assert!(
            !signs.trim_matches(' ').contains(&" ".repeat(7)),
            "a hunk holds separate changes: {signs:?}"
        );
        let first_change = start + leading;
        assert_eq!(leading, first_change.min(3), "leading context of {signs:?}");

        if let Some(previous_change_end) = previous_change_end {
            assert!(
                first_change - previous_change_end > 6,
                "changes that share a hunk are in separate ones"
            );
        }

        for row in hunk.rows() {
            let line = format!("{}{}", row.text, ending(&row));
            let source = if let RowKind::Removed { .. } = row.kind {
                old
            } else {
                new
            };
            assert_eq!(&source[row.byte_range()], row.text);

            if let RowKind::Context { old, .. } | RowKind::Removed { old } = row.kind {
                assert_eq!(
                    (old.index() as usize, line.as_str()),
                    (next_old_line, old_lines[next_old_line])
                );
                next_old_line += 1;
            }

            if let RowKind::Context { new, .. } | RowKind::Added { new } = row.kind {
                assert_eq!(new.index() as usize, next_new_line);
                rebuilt += &line;
                next_new_line += 1;
            }
        }

        let last_change_end = next_old_line - trailing;
        assert_eq!(
            trailing,
            (old_lines.len() - last_change_end).min(3),
            "trailing context of {signs:?}"
        );
        previous_change_end = Some(last_change_end);
    }

    rebuilt.extend(old_lines[next_old_line..].iter().copied());
    assert_eq!(rebuilt, new);
    // The text changes turn the old text into the new one, with every line ending as a line feed, which also ends the
    // last line.
    let normalized = |text: &str| {
        let text = text
            .split_inclusive('\n')
            .map(|line| format!("{}\n", without_ending(line)))
            .collect::<String>();
        let line_starts = [0]
            .into_iter()
            .chain(text.match_indices('\n').map(|(newline, _)| newline + 1))
            .collect_vec();

        (text, line_starts)
    };
    let ((old_text, old_starts), (new_text, new_starts)) = (normalized(old), normalized(new));
    let offset = |starts: &[usize], place: TextPosition| starts[place.line.index() as usize] + place.byte;
    let mut rebuilt = String::new();
    let mut old_end = 0;
    for change in diff.text_changes() {
        assert!(
            !(change.old.is_empty() && change.new.is_empty()),
            "an empty text change"
        );
        rebuilt += &old_text[old_end..offset(&old_starts, change.old.start)];
        rebuilt += &new_text[offset(&new_starts, change.new.start)..offset(&new_starts, change.new.end)];
        old_end = offset(&old_starts, change.old.end);
    }

    rebuilt += &old_text[old_end..];
    assert_eq!(rebuilt, new_text);

    let mut edited = String::new();
    let mut old_end = 0;
    for Edit {
        old: old_range,
        new: new_range,
    } in diff.edits()
    {
        edited += &old[old_end..old_range.start];
        edited += &new[new_range];
        old_end = old_range.end;
    }

    edited += &old[old_end..];
    assert_eq!(edited, new);
}

#[rstest]
#[case::change_in_the_middle(
    &numbered_lines(1, 10),
    &numbered_lines(1, 10).replace("5\n", "five\n"),
    &["@@ -2,7 +2,7 @@", " 2", " 3", " 4", "-5", "+five", " 6", " 7", " 8"],
)]
#[case::changes_six_lines_apart_share_a_hunk(
    &numbered_lines(1, 11),
    &numbered_lines(1, 11).replace("2\n", "two\n").replace("9\n", "nine\n"),
    &["@@ -1,11 +1,11 @@", " 1", "-2", "+two", " 3", " 4", " 5", " 6", " 7", " 8", "-9", "+nine", " 10", " 11"],
)]
#[case::changes_seven_lines_apart_get_separate_hunks(
    &numbered_lines(1, 12),
    &numbered_lines(1, 12).replace("\n2\n", "\ntwo\n").replace("10\n", "ten\n"),
    &[
        "@@ -1,5 +1,5 @@", " 1", "-2", "+two", " 3", " 4", " 5",
        "@@ -7,6 +7,6 @@", " 7", " 8", " 9", "-10", "+ten", " 11", " 12",
    ],
)]
#[case::change_between_hundreds_of_common_lines(
    &numbered_lines(1, 300),
    &numbered_lines(1, 300).replace("\n150\n", "\nchanged\n"),
    &["@@ -147,7 +147,7 @@", " 147", " 148", " 149", "-150", "+changed", " 151", " 152", " 153"],
)]
#[case::one_more_of_150_repeated_lines(
    &(prefixed_lines("a", 200) + &"x\n".repeat(150) + &prefixed_lines("b", 200)),
    &(prefixed_lines("a", 200) + &"x\n".repeat(151) + &prefixed_lines("b", 200)),
    &["@@ -348,6 +348,7 @@", " x", " x", " x", "+x", " b0", " b1", " b2"],
)]
#[case::lines_removed_from_a_run_longer_than_the_skipped_lines(
    &(numbered_lines(1, 300) + &"x\n".repeat(163)),
    &(numbered_lines(1, 300).replace("\n250\n", "\nchanged\n") + &"x\n".repeat(161)),
    &[
        "@@ -247,7 +247,7 @@", " 247", " 248", " 249", "-250", "+changed", " 251", " 252", " 253",
        "@@ -459,5 +459,3 @@", " x", " x", " x", "-x", "-x",
    ],
)]
#[case::insertion_at_the_start(
    &numbered_lines(1, 5),
    &numbered_lines(0, 5),
    &["@@ -1,3 +1,4 @@", "+0", " 1", " 2", " 3"],
)]
#[case::deletion_at_the_end(
    &numbered_lines(1, 5),
    &numbered_lines(1, 4),
    &["@@ -2,4 +2,3 @@", " 2", " 3", " 4", "-5"],
)]
#[case::added_file("", "a\nb\n", &["@@ -0,0 +1,2 @@", "+a", "+b"])]
#[case::deleted_file("a\nb\n", "", &["@@ -1,2 +0,0 @@", "-a", "-b"])]
#[case::final_newline_added(
    "a\nb",
    "a\nb\n",
    &["@@ -1,2 +1,2 @@", " a", "-b", "\\ No newline at end of file", "+b"],
)]
#[case::final_newline_missing_on_both_sides(
    "a\nb",
    "a\nc",
    &["@@ -1,2 +1,2 @@", " a", "-b", "\\ No newline at end of file", "+c", "\\ No newline at end of file"],
)]
#[case::crlf_replaced_by_lf(
    "a\r\nb\r\nc\r\n",
    "a\r\nb\nc\r\n",
    &["@@ -1,3 +1,3 @@", " a\r", "-b\r", "+b", " c\r"],
)]
#[case::identical_files("a\nb\n", "a\nb\n", &[])]
#[case::empty_files("", "", &[])]
fn hunks_match_git_diff(#[case] old: &str, #[case] new: &str, #[case] expected: &[&str]) {
    let diff = file_diff(old, new);

    assert_eq!(unified(&diff), expected);
    let rows = |sign| expected.iter().filter(|line| line.starts_with(sign)).count();
    assert_eq!(
        (diff.removed_line_count() as usize, diff.added_line_count() as usize),
        (rows('-'), rows('+'))
    );
}

/// The line diff skips the lines that long texts share at their start and end, and diffs long texts with many changes
/// with Myers' algorithm, but the hunks must keep their promises.
#[rstest]
#[case::one_line_changed_in_the_middle(numbered_lines(1, 12_000), changed_lines(12_000, |n| n == 6000))]
#[case::every_second_line_changed(numbered_lines(1, 12_000), changed_lines(12_000, |n| n.is_multiple_of(2)))]
#[case::every_tenth_line_changed(numbered_lines(1, 12_000), changed_lines(12_000, |n| n.is_multiple_of(10)))]
#[case::scattered_changes(
    numbered_lines(1, 12_000),
    changed_lines(12_000, |n| n.wrapping_mul(2_654_435_761).is_multiple_of(9)),
)]
#[case::change_in_a_long_run_of_equal_lines(
    prefixed_lines("a", 300) + &"x\n".repeat(400) + &prefixed_lines("b", 300),
    prefixed_lines("a", 300) + &"x\n".repeat(250) + "y\n" + &"x\n".repeat(150) + &prefixed_lines("b", 300),
)]
#[case::lines_removed_from_the_end_of_a_long_run(
    prefixed_lines("a", 300) + &"x\n".repeat(400) + &prefixed_lines("b", 300),
    prefixed_lines("a", 300) + &"x\n".repeat(150) + &prefixed_lines("b", 300),
)]
fn hunks_keep_their_promises(#[case] old: String, #[case] new: String) {
    check_hunks(&old, &new);
}

/// Repeated lines and long runs of equal lines let the line diff choose between many alignments, and move changes
/// over the lines that it skips.
#[rstest]
#[case::small_texts(300, 1000, 1, 300)]
#[case::repeated_lines(300, 3, 4, 300)]
#[case::long_runs(600, 4, 150, 100)]
#[case::large_repeated_texts(5000, 8, 3, 10)]
fn hunks_keep_their_promises_on_random_texts(
    #[case] max_lines: u64,
    #[case] distinct: u64,
    #[case] max_run: u64,
    #[case] texts: u32,
) {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for _ in 0..texts {
        let (old, new) = random_texts(&mut rng, max_lines, distinct, max_run);
        check_hunks(&old, &new);
    }
}

/// A text range from `start` to `end`, each a line number and a byte of the line.
type Places = ((u32, usize), (u32, usize));

#[rstest]
#[case::word_replaced("let x = f(a);\n", "let x = g(a);\n", &[(((1, 8), (1, 9)), ((1, 8), (1, 9)))])]
#[case::words_added_around_a_kept_word(
    "let x = f(a);\n",
    "let x = f(a, b) + 1;\n",
    &[(((1, 11), (1, 11)), ((1, 11), (1, 14))), (((1, 12), (1, 12)), ((1, 15), (1, 19)))],
)]
#[case::line_split_around_a_kept_word(
    "f(a, b);\n",
    "f(\n    a,\n    b,\n);\n",
    &[
        (((1, 2), (1, 2)), ((1, 2), (2, 4))),
        (((1, 4), (1, 5)), ((2, 6), (3, 4))),
        (((1, 6), (1, 6)), ((3, 5), (4, 0))),
    ],
)]
#[case::line_added("a\nb\n", "a\nx\nb\n", &[(((2, 0), (2, 0)), ((2, 0), (3, 0)))])]
#[case::line_added_at_the_end("a\n", "a\nb\n", &[(((2, 0), (2, 0)), ((2, 0), (3, 0)))])]
#[case::line_removed_at_the_start("a\nb\n", "b\n", &[(((1, 0), (2, 0)), ((1, 0), (1, 0)))])]
#[case::only_line_endings_changed("a\r\nb\r\n", "a\nb\n", &[])]
#[case::line_endings_and_a_word_changed("a\r\nb c\r\n", "a\nb d\n", &[(((2, 2), (2, 3)), ((2, 2), (2, 3)))])]
#[case::line_endings_changed_and_a_line_added("a\r\nb\r\n", "a\nb\nc\n", &[(((3, 0), (3, 0)), ((3, 0), (4, 0)))])]
// The word diff of a change takes time that grows faster than its words, so a change with more words than the word
// diff takes stays whole lines rather than taking too long.
#[case::change_with_too_many_words_stays_whole_lines(
    &("a ".repeat(30_000) + "\n"),
    &("b ".repeat(30_000) + "\n"),
    &[(((1, 0), (2, 0)), ((1, 0), (2, 0)))],
)]
fn text_changes_give_the_changed_words_of_changed_lines(
    #[case] old: &str,
    #[case] new: &str,
    #[case] expected: &[(Places, Places)],
) {
    let range = |((start_line, start_byte), (end_line, end_byte)): Places| {
        let place = |line: u32, byte| TextPosition {
            line: LineNumber::from_index(line - 1),
            byte,
        };

        place(start_line, start_byte)..place(end_line, end_byte)
    };
    let expected = expected
        .iter()
        .map(|&(old, new)| TextChange {
            old: range(old),
            new: range(new),
        })
        .collect_vec();

    assert_eq!(file_diff(old, new).text_changes(), expected);
}

#[rstest]
#[case::replacement("a\nb\nc\n", "a\nx\ny\nc\n", &[Edit { old: 2..4, new: 2..6 }])]
#[case::insertion_at_the_end("a\n", "a\nb\n", &[Edit { old: 2..2, new: 2..4 }])]
#[case::removal_at_the_start("a\nb\n", "b\n", &[Edit { old: 0..2, new: 0..0 }])]
fn edits_give_the_byte_ranges_of_changes(#[case] old: &str, #[case] new: &str, #[case] expected: &[Edit]) {
    assert_eq!(file_diff(old, new).edits().collect_vec(), expected);
}

/// The texts are longer than the margin of lines that the line diff keeps next to the lines it skips, so that a hunk
/// that shows every line needs the skipped lines too.
#[rstest]
#[case::no_context(0, 2, 4)]
#[case::three_lines(3, 2, 16)]
#[case::every_line(u32::MAX, 1, 302)]
fn the_context_lines_decide_how_many_unchanged_lines_a_hunk_shows(
    #[case] context_lines: u32,
    #[case] hunk_count: usize,
    #[case] row_count: usize,
) {
    let diff = FileDiff::with_context(
        numbered_lines(1, 300),
        changed_lines(300, |n| n == 5 || n == 290),
        context_lines,
    )
    .expect("the texts are small");

    assert_eq!(diff.hunks().len(), hunk_count);
    assert_eq!(diff.hunks().map(|hunk| hunk.rows().len()).sum::<usize>(), row_count);
}

#[test]
fn hunk_id_ignores_line_numbers_and_lines_outside_the_hunk() {
    let old = numbered_lines(1, 20);
    let new = old.replace("15\n", "fifteen\n");
    let moved_old = format!("inserted\n{}", old.replace("\n5\n", "\nfive\n"));
    let moved_new = moved_old.replace("15\n", "fifteen\n");

    let diff = file_diff(old, new);
    let moved = file_diff(moved_old, moved_new);

    let new_lines = |diff: &FileDiff| diff.hunks().map(|hunk| hunk.new_lines()).collect_vec();
    assert_ne!(new_lines(&moved), new_lines(&diff));
    assert_eq!(hunk_ids(&moved), hunk_ids(&diff));
}

#[rstest]
#[case::added_line_differs("a\nb\n", "a\nc\n", "a\nb\n", "a\nd\n")]
#[case::removed_line_differs("a\nb\n", "a\nc\n", "a\nd\n", "a\nc\n")]
#[case::removed_and_added_lines_swap("a\nb\n", "a\nc\n", "a\nc\n", "a\nb\n")]
#[case::line_ending_differs("a\nb\n", "a\nc\n", "a\nb\n", "a\nc\r\n")]
fn hunk_id_depends_on_removed_and_added_lines(
    #[case] old: &str,
    #[case] new: &str,
    #[case] other_old: &str,
    #[case] other_new: &str,
) {
    assert_ne!(
        hunk_ids(&file_diff(old, new)),
        hunk_ids(&file_diff(other_old, other_new))
    );
}

#[rstest]
fn identical_hunks_get_distinct_ids(#[values(false, true)] same_context: bool) {
    let (old, new) = three_changes(same_context, [true, true, true]);

    let ids = hunk_ids(&file_diff(old, new));

    assert_eq!(ids.len(), 3);
    assert!(ids.iter().all_unique());
}

/// The ID depends on where the removed and added lines are among the context lines of the hunk, so that a reviewed
/// hunk doesn't stay reviewed when the agent moves a line within it.
#[rstest]
#[case::added_lines_reordered(
    "fn handle(input: &str) {\n    validate(input);\n    run(input);\n}\n",
    "fn handle(input: &str) {\n    sanitize(input);\n    run(input);\n}\n",
    "fn handle(input: &str) {\n    run(input);\n    sanitize(input);\n}\n"
)]
#[case::insertion_moved_past_a_context_line(
    "fn handle(input: &str) {\n    run(input);\n}\n",
    "fn handle(input: &str) {\n    sanitize(input);\n    run(input);\n}\n",
    "fn handle(input: &str) {\n    run(input);\n    sanitize(input);\n}\n"
)]
#[case::added_line_moved_to_another_change("a\nk\nb\n", "k\nx\nb\n", "x\nk\nb\n")]
fn hunk_id_depends_on_where_the_changed_lines_are(#[case] old: &str, #[case] reviewed: &str, #[case] rewritten: &str) {
    assert_ne!(
        hunk_ids(&file_diff(old, reviewed)),
        hunk_ids(&file_diff(old, rewritten))
    );
}

/// The user reviewed two hunks with the same rows. The agent reverts the first and makes the same change at the end of
/// the file, where its context differs, so that two hunks have these removed and added lines again. The remaining hunk
/// must not take the reverted one's ID. Had the new hunk the same rows as the reverted one, no ID that depends on the
/// content could tell them apart.
#[test]
fn hunk_does_not_take_the_id_of_a_reverted_identical_hunk_when_another_appears() {
    let block = "a\nb\nc\nx\nd\ne\nf\n";
    let changed = block.replace("x\n", "y\n");
    let old = [block, &numbered_lines(1, 10), block, &numbered_lines(11, 20), "x\n"].concat();
    let reviewed = [
        &changed,
        &numbered_lines(1, 10),
        &changed,
        &numbered_lines(11, 20),
        "x\n",
    ]
    .concat();
    let rewritten = [block, &numbered_lines(1, 10), &changed, &numbered_lines(11, 20), "y\n"].concat();

    let reviewed = hunk_ids(&file_diff(old.as_str(), reviewed));
    let rewritten = hunk_ids(&file_diff(old.as_str(), rewritten));

    assert!(!rewritten.contains(&reviewed[0]));
}

/// Deciding whether a long run of regional indicators, which make flags, has a boundary of words takes time
/// proportional to the run, so the word mode must not decide it for every byte of a long line.
#[test]
fn word_mode_takes_linear_time_on_regional_indicators() {
    let old = "a".to_owned() + &"🇧".repeat(40_000) + "\n";
    let new = "b".to_owned() + &"🇧".repeat(40_001) + "\n";
    let diff = file_diff(old, new);

    let start = Instant::now();
    diff.word_highlights();

    assert!(start.elapsed() < Duration::from_secs(1), "took {:?}", start.elapsed());
}

/// Returns a text with three lines `x`, with the same context around each when `same_context` holds, and a copy of it
/// with the lines `x` that `changed` selects replaced by `y`.
fn three_changes(same_context: bool, changed: [bool; 3]) -> (String, String) {
    let block = if same_context { "a\nb\nc\nx\nd\ne\nf\n" } else { "x\n" };
    let old = [block, &numbered_lines(1, 10), block, &numbered_lines(11, 20), block].concat();
    let mut blocks = old.split_inclusive(block).map(str::to_owned).collect_vec();
    for (block, changed) in blocks.iter_mut().zip(changed) {
        if changed {
            *block = block.replacen("x\n", "y\n", 1);
        }
    }

    (old, blocks.concat())
}

/// The agent makes the same change above two hunks that the user reviewed. The new hunk must not take a reviewed ID,
/// because the user never saw it. When the context of the hunks is the same, the reviewed hunks' IDs change too, so
/// they come back unreviewed. The same diffs in the other order are those of an agent that reverts the first of three
/// reviewed hunks with the same change, whose ID the other hunks must not take.
#[rstest]
fn new_hunk_does_not_take_the_id_of_an_identical_hunk_below_it(#[values(false, true)] same_context: bool) {
    let (old, reviewed) = three_changes(same_context, [false, true, true]);
    let (_, rewritten) = three_changes(same_context, [true, true, true]);

    let reviewed = hunk_ids(&file_diff(old.as_str(), reviewed));
    let rewritten = hunk_ids(&file_diff(old.as_str(), rewritten));

    assert_eq!((reviewed.len(), rewritten.len()), (2, 3));
    assert!(!reviewed.contains(&rewritten[0]));

    if same_context {
        assert!(rewritten.iter().all(|id| !reviewed.contains(id)));
    }
}

/// Hunks with the same lines are told apart by their context, which stays the same when lines elsewhere move.
#[test]
fn identical_hunks_keep_their_ids_when_lines_outside_them_move() {
    let old = "x\n".to_owned() + &numbered_lines(1, 10) + "x\n";
    let diff = file_diff(old.as_str(), old.replace('x', "y"));
    let moved_old = old.replace("\n5\n", "\nfive\ninserted\n");

    let moved = file_diff(moved_old.as_str(), moved_old.replace('x', "y"));

    assert_eq!(hunk_ids(&moved), hunk_ids(&diff));
}

/// The IDs are stored on disk, so they must be the hash that [`crate::Hunk::id`] documents.
#[test]
fn hunk_id_hashes_the_documented_bytes() {
    let line = |sign: u8, line: &str| [&[sign][..], &(line.len() as u64).to_le_bytes(), line.as_bytes()].concat();
    let context = |text: &str| line(b' ', text);
    let id = |rows: &[Vec<u8>], count: u64, index: u64| {
        let rows_hash = xxh3_128(&rows.concat());
        let counts = [count, index].map(u64::to_le_bytes).concat();

        xxh3_128(&[rows_hash.to_le_bytes().as_slice(), &counts].concat())
    };

    // A hunk at the start and the end of the file.
    let whole_file = file_diff("a\nb\n", "a\nc");
    assert_eq!(
        hunk_ids(&whole_file),
        [id(&[context("a\n"), line(b'-', "b\n"), line(b'+', "c")], 1, 0)]
    );

    // A hunk with context between two changes.
    let two_changes = file_diff(numbered_lines(1, 12), changed_lines(12, |n| n == 4 || n == 6));
    let rows = [
        context("1\n"),
        context("2\n"),
        context("3\n"),
        line(b'-', "4\n"),
        line(b'+', "changed 4\n"),
        context("5\n"),
        line(b'-', "6\n"),
        line(b'+', "changed 6\n"),
        context("7\n"),
        context("8\n"),
        context("9\n"),
    ];
    assert_eq!(hunk_ids(&two_changes), [id(&rows, 1, 0)]);

    // Three hunks with the same rows.
    let (old, new) = three_changes(true, [true, true, true]);
    let repeated = file_diff(old, new);
    let rows = [
        context("a\n"),
        context("b\n"),
        context("c\n"),
        line(b'-', "x\n"),
        line(b'+', "y\n"),
        context("d\n"),
        context("e\n"),
        context("f\n"),
    ];
    assert_eq!(hunk_ids(&repeated), [id(&rows, 3, 0), id(&rows, 3, 1), id(&rows, 3, 2)]);
}

#[rstest]
#[case::changed_word("let x = 1;\n", "let x = 2;\n", &["-let x = [1];", "+let x = [2];"])]
#[case::appended_words("call(a)\n", "call(a).unwrap()\n", &["-call(a)", "+call(a)[.unwrap()]"])]
#[case::changed_part_of_a_word(
    "let foobar = value;\n",
    "let foobaz = value;\n",
    &["-let [foobar] = value;", "+let [foobaz] = value;"],
)]
#[case::unrelated_lines_change_as_a_whole("foo(a)\n", "bar(b)\n", &["-[foo(a)]", "+[bar(b)]"])]
#[case::lines_pair_by_similarity_rather_than_position(
    "let total = a + b;\n",
    "// Sum the parts.\nlet total = a + c;\n",
    &["-let total = a + [b];", "+[// Sum the parts.]", "+let total = a + [c];"],
)]
#[case::only_the_line_ending_changed("a\r\n", "a\n", &["-a", "+a"])]
#[case::emptied_line("a\n", "\n", &["-[a]", "+[]"])]
#[case::non_ascii_words("naïve café\n", "naïve cafe\n", &["-naïve [café]", "+naïve [cafe]"])]
#[case::combining_accent("le cafe\u{301} noir\n", "le cafe noir\n", &["-le [cafe\u{301}] noir", "+le [cafe] noir"])]
#[case::emoji_sequence(
    "the family emoji is 👨‍👩‍👧 here\n",
    "the family emoji is 👨‍👩‍👦 here\n",
    &["-the family emoji is [👨‍👩‍👧] here", "+the family emoji is [👨‍👩‍👦] here"],
)]
#[case::rows_of_several_hunks(
    &("a 1\n".to_owned() + &numbered_lines(1, 10) + "b 1\n"),
    &("a 2\n".to_owned() + &numbered_lines(1, 10) + "b 2\n"),
    &["-a [1]", "+a [2]", "-b [1]", "+b [2]"],
)]
fn word_mode_highlights_changed_words(#[case] old: &str, #[case] new: &str, #[case] expected: &[&str]) {
    assert_eq!(word_highlights(&file_diff(old, new)), expected);
}

#[test]
fn word_mode_highlights_changes_of_thousands_of_lines() {
    let old = (0..3000).map(|n| format!("value {n}\n")).collect::<String>();
    let new = (0..3000).map(|n| format!("value {n} + 1\n")).collect::<String>();

    let highlights = word_highlights(&file_diff(old, new));

    let expected = (0..3000)
        .map(|n| format!("-value {n}"))
        .chain((0..3000).map(|n| format!("+value {n}[ + 1]")))
        .collect_vec();
    assert_eq!(highlights, expected);
}

/// The table of the best pairing of a change of 1,101 removed and 1,101 added lines would take more memory than the
/// word mode allows, so it pairs the lines by position, which leaves `foo bar` without a pair.
#[test]
fn word_mode_pairs_lines_by_position_when_the_pairing_table_is_too_large() {
    let old = "foo bar\n".to_owned() + &" \n".repeat(1100);
    let new = "  \n".repeat(1100) + "foo baz\n";

    let highlights = word_highlights(&file_diff(old, new));

    assert_eq!(highlights.first().unwrap(), "-[foo bar]");
    assert_eq!(highlights.last().unwrap(), "+[foo baz]");
}

/// The time of a word diff grows with the words of the lines, so lines with too many words between their first and
/// their last changed word are highlighted as a whole.
#[test]
fn word_mode_highlights_lines_with_too_many_words_as_a_whole() {
    let old = (0..100_001).map(|n| format!(" {n}")).collect::<String>() + "\n";
    let new = old.replacen(" 0 ", " zero ", 1).replacen(" 100000\n", " last\n", 1);

    let highlights = word_highlights(&file_diff(old.as_str(), new.as_str()));

    assert_eq!(
        highlights,
        [
            format!("-[{}]", old.trim_end_matches('\n')),
            format!("+[{}]", new.trim_end_matches('\n'))
        ]
    );
}

/// A row keeps the highlight that it was set to last, whatever the order in which the rows are set.
#[test]
fn set_highlights_stay_with_their_rows() {
    let diff = FileDiff::new("a b\nc d\nkeep\n", "a x\nc y\nkeep\n").unwrap();
    let rows = diff.hunks().flat_map(|hunk| hunk.rows()).collect_vec();
    let mut highlights = Highlights::whole_lines(&diff);

    highlights.set(&rows[2], RowHighlight::Ranges(slice::from_ref(&(2..3))));
    highlights.set(&rows[0], RowHighlight::Ranges(&[0..1, 2..3]));
    highlights.set(&rows[2], RowHighlight::Ranges(slice::from_ref(&(0..1))));
    highlights.set(&rows[1], RowHighlight::WholeLine);

    assert_eq!(
        marked_rows(&diff, &highlights),
        ["-[a] [b]", "-[c d]", "+[a] x", "+[c y]"]
    );
}

/// The word highlights of one hunk are those that the word mode gives the hunk in the whole file, and the other rows
/// keep what they had.
#[test]
fn word_highlights_of_one_hunk_are_those_of_the_word_mode() {
    let old = "a 1\n".to_owned() + &numbered_lines(1, 10) + "b 1\n";
    let new = "a 2\n".to_owned() + &numbered_lines(1, 10) + "b 2\n";
    let diff = FileDiff::new(old, new).unwrap();
    let second_hunk = diff.hunk(1).unwrap();
    let second_rows = second_hunk
        .rows()
        .filter(|row| !matches!(row.kind, RowKind::Context { .. }));
    let mut highlights = Highlights::whole_lines(&diff);
    for row in second_rows {
        highlights.set(&row, RowHighlight::Ranges(&[]));
    }

    highlights.set_word_highlights(&second_hunk);

    assert_eq!(
        marked_rows(&diff, &highlights),
        ["-[a 1]", "+[a 2]", "-b [1]", "+b [2]"]
    );
}

#[rstest]
#[case::ascii("let x_1 =  a+(b);", &["let", " ", "x_1", " ", "=", "  ", "a", "+", "(", "b", ")", ";"])]
#[case::non_ascii("let x_1 =  e\u{301}+👨‍👩‍👧;", &["let", " ", "x_1", " ", "=", "  ", "e\u{301}", "+", "👨‍👩‍👧", ";"])]
fn words_are_runs_of_letters_runs_of_whitespace_and_other_characters(#[case] line: &str, #[case] expected: &[&str]) {
    let words = words(line).map(|word| &line[word]).collect_vec();

    assert_eq!(words, expected);
}

#[test]
fn the_word_mode_pairs_each_changed_line_with_the_line_that_replaced_it() {
    // The first removed line resembles no added line, and the second resembles the second added line, after a line
    // that the change inserted.
    let diff = file_diff(
        "the first line\nfn two() -> u32 { 2 }\nkept\n",
        "zzz qqq\nfn two() -> u32 { 22 }\nkept\n",
    );
    let rows = diff.hunk(0).expect("the diff has a hunk").rows().collect_vec();
    let text = |index: usize| rows[index].text;

    let pairs = diff
        .word_highlights()
        .pairs()
        .map(|(removed, added)| (text(removed), text(added)))
        .collect_vec();

    assert_eq!(pairs, [("fn two() -> u32 { 2 }", "fn two() -> u32 { 22 }")]);
}
