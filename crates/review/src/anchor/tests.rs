use std::{assert_matches, ops::Range};

use itertools::Itertools;
use jujuba_model::{LineNumber, TextChange, TextPosition};
use proptest::prelude::*;
use rstest::rstest;

use crate::{Anchor, AnchorError, Location, TextVersion};

const TEXT: [&str; 9] = ["one", "two", "three", "four", "five", "six", "seven", "eight", "nine"];

fn line(number: u32) -> LineNumber {
    LineNumber::from_index(number - 1)
}

/// The position at `byte` of the line `number`.
fn at(number: u32, byte: usize) -> TextPosition {
    TextPosition {
        line: line(number),
        byte,
    }
}

/// The whole lines from `first` to `last`.
fn lines(first: u32, last: u32) -> Range<TextPosition> {
    at(first, 0)..at(last + 1, 0)
}

fn old() -> TextVersion {
    TextVersion::new(*b"old")
}

fn new() -> TextVersion {
    TextVersion::new(*b"new")
}

/// An anchor on `range` in the version `old()` of `text`.
fn anchor(text: &[&str], range: Range<TextPosition>) -> Anchor {
    let last = range.end.line_before().unwrap();
    let lines = &text[range.start.line.index() as usize..=last.index() as usize];

    Anchor::new(old(), range, lines.iter().copied()).unwrap()
}

/// A change that replaces the old lines from `old.0` up to `old.1`, exclusive, with the new lines from `new.0` up to
/// `new.1`, exclusive.
fn change(old: (u32, u32), new: (u32, u32)) -> TextChange {
    TextChange {
        old: at(old.0, 0)..at(old.1, 0),
        new: at(new.0, 0)..at(new.1, 0),
    }
}

/// The lines of `text` after `changes`, which must be changes of whole lines. Each line that a change adds is `added`.
fn changed(text: &[&'static str], changes: &[TextChange]) -> Vec<&'static str> {
    let mut lines = Vec::new();
    let mut next = 0;
    for change in changes {
        let (old_start, old_end) = (
            change.old.start.line.index() as usize,
            change.old.end.line.index() as usize,
        );
        lines.extend(&text[next..old_start]);
        lines.extend(std::iter::repeat_n(
            "added",
            (change.new.end.line.get() - change.new.start.line.get()) as usize,
        ));
        next = old_end;
    }

    lines.extend(&text[next..]);

    lines
}

#[test]
fn the_anchors_own_version_keeps_the_comment_in_place() {
    let anchor = anchor(&TEXT, lines(4, 5));

    assert_matches!(anchor.locate(&old(), &old(), &TEXT, &[]), Some(Location::SameVersion));
}

/// A diff from another version than the anchor's says nothing about where the anchored text went.
#[test]
fn a_diff_from_another_version_doesnt_locate_the_comment() {
    let anchor = anchor(&TEXT, lines(4, 5));

    assert_matches!(
        anchor.locate(&TextVersion::new(*b"other"), &new(), &TEXT, &[change((1, 1), (1, 3))]),
        None
    );
}

#[rstest]
#[case::lines_inserted_above(&[change((1, 1), (1, 3))], lines(6, 7))]
#[case::lines_removed_above(&[change((1, 3), (1, 1))], lines(2, 3))]
#[case::lines_inserted_right_before(&[change((4, 4), (4, 5))], lines(5, 6))]
#[case::line_above_replaced(&[change((3, 4), (3, 5))], lines(5, 6))]
#[case::lines_inserted_right_after(&[change((6, 6), (6, 9))], lines(4, 5))]
#[case::several_changes(&[change((1, 2), (1, 1)), change((3, 3), (2, 5)), change((7, 8), (9, 9))], lines(6, 7))]
fn changes_that_dont_touch_the_lines_move_the_comment_with_them(
    #[case] changes: &[TextChange],
    #[case] expected: Range<TextPosition>,
) {
    let anchor = anchor(&TEXT, lines(4, 5));
    let text = changed(&TEXT, changes);

    let Some(Location::Moved(updated)) = anchor.locate(&old(), &new(), &text, changes) else {
        panic!(
            "the comment didn't move: {:?}",
            anchor.locate(&old(), &new(), &text, changes)
        );
    };
    assert_eq!(updated.version(), &new());
    assert_eq!(updated.range(), expected);
    assert_eq!(updated.lines(), anchor.lines());
}

#[rstest]
#[case::first_line_replaced(&[change((4, 5), (4, 6))], Some(5))]
#[case::last_line_replaced(&[change((1, 1), (1, 2)), change((5, 6), (6, 6))], Some(5))]
#[case::lines_removed(&[change((3, 6), (3, 3))], Some(2))]
#[case::lines_inserted_between(&[change((5, 5), (5, 7))], Some(6))]
#[case::all_lines_removed(&[change((1, 10), (1, 1))], None)]
fn a_change_that_touches_the_lines_makes_the_comment_outdated_after_it(
    #[case] changes: &[TextChange],
    #[case] after: Option<u32>,
) {
    let anchor = anchor(&TEXT, lines(4, 5));

    assert_matches!(
        anchor.locate(&old(), &new(), &changed(&TEXT, changes), changes),
        Some(Location::Outdated { after: found }) if found == after.map(line)
    );
}

/// A comment on text within a line, such as a token, follows the text while the changes around it, also on its line,
/// leave it as it is, and only a change of the text itself makes the comment outdated.
#[rstest]
#[case::words_changed_after_it_on_its_line(
    &["let x = f(a);"],
    &["let x = f(b, c);"],
    &[(at(1, 10), at(1, 11), at(1, 10), at(1, 14))],
    Some(at(1, 8)..at(1, 9)),
)]
#[case::words_added_before_it_on_its_line(
    &["let x = f(a);"],
    &["let x = 1 + f(a);"],
    &[(at(1, 8), at(1, 8), at(1, 8), at(1, 12))],
    Some(at(1, 12)..at(1, 13)),
)]
#[case::line_broken_before_it(
    &["let x = f(a);"],
    &["let x =", "    f(a);"],
    &[(at(1, 7), at(1, 8), at(1, 7), at(2, 4))],
    Some(at(2, 4)..at(2, 5)),
)]
#[case::lines_added_above_and_its_line_changed(
    &["let x = f(a);"],
    &["// f", "let y = f(a);"],
    &[(at(1, 0), at(1, 0), at(1, 0), at(2, 0)), (at(1, 4), at(1, 5), at(2, 4), at(2, 5))],
    Some(at(2, 8)..at(2, 9)),
)]
#[case::the_text_itself_replaced(
    &["let x = f(a);"],
    &["let x = g(a);"],
    &[(at(1, 8), at(1, 9), at(1, 8), at(1, 9))],
    None,
)]
fn text_within_a_line_follows_the_changes_around_it(
    #[case] old_text: &[&str],
    #[case] new_text: &[&str],
    #[case] changes: &[(TextPosition, TextPosition, TextPosition, TextPosition)],
    #[case] expected: Option<Range<TextPosition>>,
) {
    // The token `f` of `let x = f(a);`.
    let anchor = anchor(old_text, at(1, 8)..at(1, 9));
    let changes = changes
        .iter()
        .map(|&(old_start, old_end, new_start, new_end)| TextChange {
            old: old_start..old_end,
            new: new_start..new_end,
        })
        .collect_vec();

    match (anchor.locate(&old(), &new(), new_text, &changes), expected) {
        (Some(Location::Moved(updated)), Some(expected)) => {
            assert_eq!(updated.snippet().collect_vec(), ["f"]);
            assert_eq!(updated.range(), expected);
        }
        (Some(Location::Outdated { after }), None) => assert_eq!(after, Some(line(1))),
        (location, _) => panic!("unexpected location {location:?}"),
    }
}

/// An insertion within anchored text changes it, as one at its ends doesn't.
#[test]
fn text_inserted_within_the_anchored_text_makes_the_comment_outdated() {
    // `f(a)` of `let x = f(a);`, and a change that inserts `b, ` before the `a`.
    let anchor = anchor(&["let x = f(a);"], at(1, 8)..at(1, 12));
    let changes = [TextChange {
        old: at(1, 10)..at(1, 10),
        new: at(1, 10)..at(1, 13),
    }];

    assert_matches!(
        anchor.locate(&old(), &new(), &["let x = f(b, a);"], &changes),
        Some(Location::Outdated { .. })
    );
}

/// One step of a random edit of a text.
#[derive(Clone, Copy, Debug)]
enum Edit {
    Keep,
    Remove,
    Insert,
    Replace,
}

proptest! {
    /// The comment follows its lines exactly when an edit keeps all of them together, and is outdated otherwise.
    #[test]
    fn the_comment_follows_its_lines_while_the_edits_keep_them(
        old_len in 1..30usize,
        first in 0..30usize,
        extra in 0..4usize,
        edits in prop::collection::vec(
            prop_oneof![
                4 => Just(Edit::Keep),
                1 => Just(Edit::Remove),
                1 => Just(Edit::Insert),
                1 => Just(Edit::Replace),
            ],
            0..40,
        ),
    ) {
        let text = (0..old_len).map(|index| format!("line {index}")).collect_vec();
        let text = text.iter().map(String::as_str).collect_vec();
        let first = first % old_len;
        let last = (first + extra).min(old_len - 1);
        let to_place = |index: usize| TextPosition::line_start(LineNumber::from_index(index as u32));

        // The old index of each line of the new text, or `None` for a line that the edits inserted, and the changes.
        let mut new_lines: Vec<Option<usize>> = Vec::new();
        let mut changes = Vec::new();
        let mut change_start: Option<(usize, usize)> = None;
        let mut old_index = 0;
        let rest = std::iter::repeat_n(Edit::Keep, old_len);
        for edit in edits.into_iter().chain(rest) {
            let removes = old_index < old_len && matches!(edit, Edit::Remove | Edit::Replace);
            let inserts = matches!(edit, Edit::Insert | Edit::Replace);
            let keeps = old_index < old_len && matches!(edit, Edit::Keep);

            if (removes || inserts) && change_start.is_none() {
                change_start = Some((old_index, new_lines.len()));
            }
            if keeps && let Some((old_start, new_start)) = change_start.take() {
                changes.push(TextChange {
                    old: to_place(old_start)..to_place(old_index),
                    new: to_place(new_start)..to_place(new_lines.len()),
                });
            }

            if keeps {
                new_lines.push(Some(old_index));
            }
            if removes || keeps {
                old_index += 1;
            }
            if inserts {
                new_lines.push(None);
            }
        }
        if let Some((old_start, new_start)) = change_start {
            changes.push(TextChange {
                old: to_place(old_start)..to_place(old_index),
                new: to_place(new_start)..to_place(new_lines.len()),
            });
        }
        let new_text = new_lines.iter().map(|line| line.map_or("inserted", |index| text[index])).collect_vec();

        let anchor = anchor(&text, to_place(first)..to_place(last + 1));
        let location = anchor.locate(&old(), &new(), &new_text, &changes);

        let new_first = new_lines.iter().position(|&line| line == Some(first));
        let kept_together = new_first.is_some_and(|new_first| {
            (first..=last).enumerate().all(|(offset, old)| new_lines.get(new_first + offset) == Some(&Some(old)))
        });
        match location {
            Some(Location::Moved(updated)) => {
                prop_assert!(kept_together);
                let new_first = new_first.unwrap();
                prop_assert_eq!(updated.range(), to_place(new_first)..to_place(new_first + last - first + 1));
            }
            Some(Location::Outdated { after }) => {
                prop_assert!(!kept_together);
                prop_assert!(after.is_none_or(|after| after.get() as usize <= new_lines.len()));
            }
            location => prop_assert!(false, "the versions differ, but the location is {location:?}"),
        }
    }
}

#[rstest]
#[case::moved(&["zero", "one", "two", "three", "four", "five"], Some(lines(5, 6)), None)]
#[case::changed(&["one", "two", "three", "FOUR", "five"], None, Some(5))]
#[case::copied(&["four", "five", "four", "five"], None, Some(4))]
#[case::text_emptied(&[], None, None)]
fn without_a_diff_the_comment_moves_to_the_only_copy_of_its_lines(
    #[case] text: &[&str],
    #[case] expected: Option<Range<TextPosition>>,
    #[case] after: Option<u32>,
) {
    let anchor = anchor(&TEXT, lines(4, 5));

    match (anchor.locate_without_diff(&new(), text), expected) {
        (Location::Moved(updated), Some(expected)) => assert_eq!(updated.range(), expected),
        (Location::Outdated { after: found }, None) => assert_eq!(found, after.map(line)),
        (location, _) => panic!("unexpected location {location:?}"),
    }
}

#[rstest]
#[case::lines(lines(2, 3), &["two", "three"])]
#[case::text_in_one_line(at(3, 1)..at(3, 4), &["hre"])]
#[case::text_across_lines(at(2, 1)..at(4, 2), &["wo", "three", "fo"])]
#[case::text_to_the_end_of_a_line(at(2, 1)..at(3, 0), &["wo"])]
fn the_snippet_holds_the_anchored_text(#[case] range: Range<TextPosition>, #[case] expected: &[&str]) {
    let anchor = anchor(&TEXT, range);

    assert_eq!(anchor.snippet().collect_vec(), expected);
}

#[test]
fn invalid_ranges_are_rejected() {
    let text = ["é"];

    assert_matches!(
        Anchor::new(old(), lines(1, 2), ["one"]),
        Err(AnchorError::LineCount { expected: 2, actual: 1 })
    );
    assert_matches!(
        Anchor::new(old(), lines(1, 2), ["a", "b\nc"]),
        Err(AnchorError::LineFeed { line: found }) if found == line(2)
    );
    assert_matches!(
        Anchor::new(old(), at(1, 0)..at(1, 1), text),
        Err(AnchorError::NotCharBoundary { byte: 1, .. })
    );
    assert_matches!(
        Anchor::new(old(), at(1, 0)..at(1, 3), text),
        Err(AnchorError::NotCharBoundary { byte: 3, .. })
    );
    assert_matches!(Anchor::new(old(), at(1, 2)..at(1, 2), text), Err(AnchorError::Empty));
}
