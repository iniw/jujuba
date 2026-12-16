use std::assert_matches;

use itertools::Itertools as _;
use jujuba_model::{ChangeId, HunkId};
use jujuba_outline::{Level, Node, Tree};
use rstest::rstest;

use super::commits::file;
use crate::{
    app::{
        Comments, SplitMode,
        layout::{Item, Layout, Row},
        placement::CommentPlacements,
    },
    commits::{CommitDetails, CommitModel},
    content::SizeLimits,
};

fn commits() -> Vec<CommitModel> {
    // Lines far apart, so that the second file has two hunks.
    let old = (1..=20).map(|line| format!("{line}\n")).collect::<String>();
    let new = old.replace("2\n", "two\n").replace("19\n", "nineteen\n");
    let commit = |change: &str, description: &str, files| {
        CommitModel::new(
            ChangeId::from(change),
            description,
            CommitDetails::default(),
            files,
            SizeLimits::default(),
        )
    };

    vec![
        commit(
            "kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk",
            "first\nsecond\n",
            vec![file("a", b"a\n", b"b\n")],
        ),
        commit(
            "llllllllllllllllllllllllllllllll",
            "",
            vec![file("b", old.as_bytes(), new.as_bytes())],
        ),
    ]
}

fn tree(commits: &[CommitModel]) -> Tree<HunkId> {
    let mut tree = Tree::builder();
    for commit in commits {
        commit.add_to(&mut tree);
    }

    tree.build()
}

/// The item that shows the row `row`, and the row within it.
fn item(layout: &Layout, row: u32) -> (Item, u32) {
    match layout.row(row) {
        Some(Row { item, offset, .. }) => (item, offset),
        _ => panic!("row {row} isn't an item's"),
    }
}

/// Each line shows on one row of its hunk: inline, the row of its index, on both sides, and side by side, a row that
/// shows it on one side or on both.
#[rstest]
fn each_line_shows_in_a_row_of_its_hunk(#[values(false, true)] split: bool) {
    let commits = commits();
    let tree = tree(&commits);
    let mut placements = CommentPlacements::default();
    let comments = Comments::default();
    placements.update(&commits, Some(&comments));
    let mut layout = Layout::default();
    layout.update(
        &commits,
        &placements,
        Some(&comments),
        if split { SplitMode::Auto } else { SplitMode::Inline },
    );

    for line in tree.nodes(Level::Line) {
        let rows = layout.rows_of(line);
        assert_eq!(rows.len(), 1);
        let index = u32::try_from(line.index_in_parent()).expect("a hunk has few lines");

        match layout.row(rows.start).expect("the row is an item's") {
            Row {
                commit,
                item: Item::Rows { file, hunk, start, .. },
                offset,
            } => {
                let lines = layout.lines_of_row(commit, file, hunk, start + offset);

                if split {
                    assert!(lines.contains(&Some(index)), "{lines:?}");
                } else {
                    assert_eq!(lines, [Some(index); 2]);
                }

                assert_eq!(hunk, line.parent().map(Node::index_in_parent).unwrap_or_default());
            }
            Row {
                item: Item::DescriptionLines { start, .. },
                offset,
                ..
            } => assert_eq!(start + offset, index),
            Row {
                item: Item::DescriptionPlaceholder,
                ..
            } => assert_eq!(index, 0),
            Row { item, .. } => panic!("{item:?} isn't the item of a line"),
        }
    }
}

#[test]
fn nodes_take_the_rows_of_their_children() {
    let commits = commits();
    let tree = tree(&commits);
    let mut placements = CommentPlacements::default();
    let comments = Comments::default();
    placements.update(&commits, Some(&comments));
    let mut layout = Layout::default();
    layout.update(&commits, &placements, Some(&comments), SplitMode::Inline);

    for level in [Level::Commit, Level::Entry, Level::Hunk] {
        for node in tree.nodes(level) {
            let rows = layout.rows_of(node);

            for child in node.children() {
                let child_rows = layout.rows_of(child);
                assert!(
                    rows.start <= child_rows.start && child_rows.end <= rows.end,
                    "{level:?}"
                );
            }
        }
    }

    // A file's hunk starts with its header, and a description's hunk, which has none, with its first line.
    for hunk in tree.nodes(Level::Hunk) {
        assert_matches!(
            item(&layout, layout.rows_of(hunk).start),
            (
                Item::Hunk { .. } | Item::DescriptionLines { start: 0, .. } | Item::DescriptionPlaceholder,
                0
            )
        );
    }

    // The commits follow each other.
    let commit_rows = tree
        .nodes(Level::Commit)
        .map(|commit| layout.rows_of(commit))
        .collect_vec();
    assert_eq!(commit_rows[0].start, 0);
    assert_eq!(commit_rows[0].end, commit_rows[1].start);
    assert_eq!(commit_rows[1].end, layout.height());
}

#[test]
fn a_commit_that_didn_t_change_keeps_its_layout() {
    let mut commits = commits();
    let mut placements = CommentPlacements::default();
    let comments = Comments::default();
    placements.update(&commits, Some(&comments));
    let mut layout = Layout::default();
    layout.update(&commits, &placements, Some(&comments), SplitMode::Inline);

    assert!(
        !layout.update(&commits, &placements, Some(&comments), SplitMode::Inline),
        "nothing changed"
    );

    commits[1] = CommitModel::new(
        ChangeId::from("llllllllllllllllllllllllllllllll"),
        "a description now\n",
        CommitDetails::default(),
        Vec::new(),
        SizeLimits::default(),
    );
    placements.update(&commits, Some(&comments));
    assert!(layout.update(&commits, &placements, Some(&comments), SplitMode::Inline));

    let tree = tree(&commits);
    let second = tree.root().child(1).expect("the stack has two commits");
    assert_eq!(layout.rows_of(second).len(), 2, "the description's header and its line");
}

#[test]
fn reordering_commits_with_same_keys_rebuilds_row_offsets() {
    let mut commits = commits();
    let comments = Comments::default();
    let mut placements = CommentPlacements::default();
    placements.update(&commits, Some(&comments));
    let mut layout = Layout::default();
    layout.update(&commits, &placements, Some(&comments), SplitMode::Inline);

    let tree_before = tree(&commits);
    let first_height = layout.rows_of(tree_before.root().child(0).unwrap()).len();
    let second_height = layout.rows_of(tree_before.root().child(1).unwrap()).len();
    assert_ne!(first_height, second_height);

    // Swap commit order without modifying either commit model or comment revisions.
    commits.swap(0, 1);
    placements.update(&commits, Some(&comments));
    assert!(layout.update(&commits, &placements, Some(&comments), SplitMode::Inline));

    let tree_after = tree(&commits);
    let new_first = layout.rows_of(tree_after.root().child(0).unwrap());
    let new_second = layout.rows_of(tree_after.root().child(1).unwrap());
    assert_eq!(new_first.start, 0);
    assert_eq!(new_first.len(), second_height);
    assert_eq!(new_second.start, new_first.end);
    assert_eq!(new_second.len(), first_height);
    assert_eq!(new_second.end, layout.height());
}
