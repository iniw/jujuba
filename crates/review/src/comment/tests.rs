use std::collections::HashMap;

use itertools::Itertools;
use model::{ChangeId, CommitId, LineNumber, RepoPath, Side, TextPosition};
use rstest::rstest;
use uuid::Uuid;

use crate::{
    Anchor, Body, ChangeRange, Comment, CommentId, CommentTarget, CommentTargets, TextLevel, TextVersion,
    in_stack_order,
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

/// A range comes before the commits in it, and the comments on lines come in the order of the positions that the app
/// gives them, not of their anchors' line numbers, which belong to different versions when a comment is outdated.
#[test]
fn comments_follow_the_stack_then_the_range_then_files_then_positions() {
    let newer = ChangeId::from("mmmmmmmmyyyyyyyymmmmmmmmyyyyyyyy");
    let older = ChangeId::from("kkkkkkkkxxxxxxxxkkkkkkkkxxxxxxxx");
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
    let mut comment = |change: &ChangeId, target, position: u32, body: &str| {
        let comment = Comment {
            id: CommentId::generate(),
            commits: ChangeRange::one(change.clone()),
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
        Comment {
            commits: ChangeRange::new([newer.clone(), older.clone()]).unwrap(),
            ..comment(&newer, CommentTarget::Commits, 0, "1")
        },
        comment(&gone, CommentTarget::Commits, 0, "13"),
        comment(&older, CommentTarget::Commits, 0, "12"),
        comment(&newer, lines("src/a.rs", Side::New, 1), 30, "11"),
        comment(&newer, lines("src/a.rs", Side::New, 9), 10, "8"),
        comment(&newer, lines("src/a.rs", Side::New, 5), 20, "10"),
        comment(&newer, lines("src/a.rs", Side::Old, 2), 10, "9"),
        comment(
            &newer,
            CommentTarget::File {
                path: RepoPath::new("src/a.rs"),
            },
            0,
            "7",
        ),
        comment(&newer, lines("src/a/b.rs", Side::New, 1), 0, "6"),
        comment(
            &newer,
            CommentTarget::File {
                path: RepoPath::new("README"),
            },
            0,
            "5",
        ),
        comment(
            &newer,
            CommentTarget::Description {
                change: newer.clone(),
                anchor: anchor(1),
                level: TextLevel::Line,
            },
            0,
            "4",
        ),
        comment(&newer, CommentTarget::Commits, 0, "2"),
        comment(&newer, CommentTarget::Commits, 0, "3"),
    ];
    let stack = [newer.clone(), older.clone()];
    let ordered = in_stack_order(&stack, &comments, |comment| positions[&comment.id]);

    assert_eq!(
        ordered.iter().map(|comment| comment.body.as_ref()).collect_vec(),
        (1..=13).map(|place| place.to_string()).collect_vec()
    );
}
