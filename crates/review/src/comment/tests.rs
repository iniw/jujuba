use std::collections::HashMap;

use itertools::Itertools;
use jujuba_model::{ChangeId, CommitId, LineNumber, RepoPath, Side, TextPosition};
use rstest::rstest;
use uuid::Uuid;

use crate::{
    Anchor, Body, ChangeRange, Comment, CommentId, CommentTarget, CommentTargets, TextLevel, TextVersion,
    in_review_order,
};

#[rstest]
#[case::plain("Why?", Some("Why?"))]
#[case::trailing_newline("Why?\n", Some("Why?"))]
#[case::leading_blank_lines("\n  \nWhy?", Some("Why?"))]
#[case::indented_first_line("\n    let x = 1;\nWhy?\n", Some("    let x = 1;\nWhy?"))]
#[case::empty("", None)]
#[case::blank(" \n\t\n", None)]
fn a_body_keeps_its_text_without_surrounding_blank_lines(#[case] text: &str, #[case] expected: Option<&str>) {
    assert_eq!(Body::new(text).as_ref().map(AsRef::as_ref), expected);
}

#[rstest]
#[case::nil(Uuid::nil())]
#[case::max(Uuid::max())]
#[case::v4(Uuid::from_u128(0x67e5_5044_10b1_426f_9247_bb68_0e5f_e0c8))]
fn other_uuids_arent_comment_ids(#[case] uuid: Uuid) {
    assert!(CommentId::try_from(uuid).is_err());
}

/// Ranges follow review order (oldest commit first, with wider ranges before narrower ones), descriptions within a
/// range come oldest first, and the comments on lines come in the order of the positions that the app gives them, not
/// of their anchors' line numbers, which belong to different versions when a comment is outdated.
#[test]
fn comments_follow_review_order_then_the_range_then_files_then_positions() {
    let newest = ChangeId::from("mmmmmmmmyyyyyyyymmmmmmmmyyyyyyyy");
    let middle = ChangeId::from("llllllllzzzzzzzzllllllllzzzzzzzz");
    let oldest = ChangeId::from("kkkkkkkkxxxxxxxxkkkkkkkkxxxxxxxx");
    let gone = ChangeId::from("ppppppppqqqqqqqqppppppppqqqqqqqq");
    let text = ["one", "two", "three", "four", "five", "six", "seven", "eight", "nine"];
    let anchor = |line: u32| {
        let start = TextPosition::line_start(LineNumber::from_index(line - 1));
        let end = TextPosition::line_start(LineNumber::from_index(line));

        Anchor::new(TextVersion::new(*b"v"), start..end, [text[line as usize - 1]]).unwrap()
    };
    let lines = |path: &str, side, line| CommentTarget::Text {
        path: RepoPath::new(path),
        side,
        anchor: anchor(line),
        level: TextLevel::Line,
    };
    let mut positions = HashMap::new();
    let mut comment = |changes: &[&ChangeId], target, position: u32, body: &str| {
        let comment = Comment {
            id: CommentId::generate(),
            commits: ChangeRange::new(changes.iter().copied().cloned().collect_vec()).unwrap(),
            written_on: CommitId::from("0".repeat(40)),
            targets: CommentTargets::one(target),
            body: Body::new(body).unwrap(),
            yanked: false,
        };
        positions.insert(comment.id, position);

        comment
    };
    // Each comment's body is its place in the order.
    let comments = [
        comment(&[&newest, &middle, &oldest], CommentTarget::Commits, 0, "1"),
        comment(
            &[&newest, &middle, &oldest],
            CommentTarget::Description {
                change: newest.clone(),
                anchor: anchor(1),
                level: TextLevel::Line,
            },
            0,
            "3",
        ),
        comment(
            &[&newest, &middle, &oldest],
            CommentTarget::Description {
                change: oldest.clone(),
                anchor: anchor(1),
                level: TextLevel::Line,
            },
            0,
            "2",
        ),
        comment(&[&middle, &oldest], CommentTarget::Commits, 0, "4"),
        comment(&[&gone], CommentTarget::Commits, 0, "18"),
        comment(&[&newest], CommentTarget::Commits, 0, "17"),
        comment(&[&middle], CommentTarget::Commits, 0, "16"),
        comment(&[&newest, &middle], CommentTarget::Commits, 0, "15"),
        comment(&[&oldest], lines("src/a.rs", Side::New, 1), 30, "14"),
        comment(&[&oldest], lines("src/a.rs", Side::New, 9), 10, "11"),
        comment(&[&oldest], lines("src/a.rs", Side::New, 5), 20, "13"),
        comment(&[&oldest], lines("src/a.rs", Side::Old, 2), 10, "12"),
        comment(
            &[&oldest],
            CommentTarget::File {
                path: RepoPath::new("src/a.rs"),
            },
            0,
            "10",
        ),
        comment(&[&oldest], lines("src/a/b.rs", Side::New, 1), 0, "9"),
        comment(
            &[&oldest],
            CommentTarget::File {
                path: RepoPath::new("README"),
            },
            0,
            "8",
        ),
        comment(
            &[&oldest],
            CommentTarget::Description {
                change: oldest.clone(),
                anchor: anchor(1),
                level: TextLevel::Line,
            },
            0,
            "7",
        ),
        comment(&[&oldest], CommentTarget::Commits, 0, "5"),
        comment(&[&oldest], CommentTarget::Commits, 0, "6"),
    ];
    let stack = [newest.clone(), middle.clone(), oldest.clone()];
    let ordered = in_review_order(&stack, &comments, |comment| positions[&comment.id]);

    assert_eq!(
        ordered.map(|comment| comment.body.as_ref()).collect_vec(),
        (1..=18).map(|place| place.to_string()).collect_vec()
    );
}
