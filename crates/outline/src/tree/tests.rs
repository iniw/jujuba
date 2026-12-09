use std::cmp;

use itertools::Itertools;
use rstest::rstest;
use strum::IntoEnumIterator;

use crate::{
    Level, Part, Tree,
    fixture::{Commit, FOLDERS, File, Hunk, STACK, add, build, describe, describe_part, fill, find},
};

#[test]
fn a_token_knows_its_line_and_its_index_within_it() {
    let tree = build(STACK);

    // The line before the token's line has no tokens, so both lines' tokens start at the same index.
    let token = find(&tree, "top › c.rs › c1 › +6 › token 0");

    assert_eq!(token.parent().map(describe).as_deref(), Some("top › c.rs › c1 › +6"));
}

#[test]
fn the_hunks_of_a_commit_are_its_description_s_then_those_of_its_files() {
    let tree = build(STACK);

    let hunks = find(&tree, "top").descendants(Level::Hunk).map(describe);

    assert_eq!(
        hunks.collect_vec(),
        [
            "top › description › text",
            "top › a.rs › a1",
            "top › a.rs › a2",
            "top › c.rs › c1"
        ]
    );
}

#[test]
fn a_tree_built_with_the_memory_of_another_has_only_its_own_nodes() {
    let stack = &[Commit {
        id: "other",
        description_lines: 1,
        files: &[File {
            path: "z.rs",
            hunks: &[Hunk {
                key: "z1",
                lines: &["+1 3"],
            }],
        }],
    }];

    let tree = fill(build(STACK).into_builder(), stack);

    let nodes = Level::iter().flat_map(|level| tree.nodes(level)).map(describe);
    assert_eq!(
        nodes.collect_vec(),
        [
            "root",
            "other",
            "other › description",
            "other › z.rs",
            "other › description › text",
            "other › z.rs › z1",
            "other › description › text › +1",
            "other › z.rs › z1 › +1",
            "other › z.rs › z1 › +1 › token 0",
            "other › z.rs › z1 › +1 › token 1",
            "other › z.rs › z1 › +1 › token 2",
        ]
    );
}

#[test]
fn a_copied_commit_is_the_commit_built_again() {
    let source = build(STACK);
    let commit = |id| {
        source
            .root()
            .children()
            .find(|commit| describe(*commit) == id)
            .expect("the stack has the commit")
    };
    // Every node of a tree, with the number of its children.
    let nodes = |tree: &Tree<&'static str>| {
        Level::iter()
            .flat_map(|level| {
                tree.nodes(level)
                    .map(|node| (describe(node), node.children().len()))
                    .collect_vec()
            })
            .collect_vec()
    };

    // The commits in another order, some copied and some built, so that every level of a copy moves.
    let mut tree = Tree::builder();
    tree.copy_commit(commit("bottom"));
    add(&mut tree, &STACK[0]);
    tree.copy_commit(commit("middle"));
    tree.copy_commit(commit("top"));
    let copied = tree.build();

    let mut tree = Tree::builder();
    for index in [2, 0, 1, 0] {
        add(&mut tree, &STACK[index]);
    }

    let built = tree.build();

    assert_eq!(nodes(&copied), nodes(&built));
}

#[test]
fn the_folders_of_a_commit_are_the_directories_of_its_files() {
    let tree = build(FOLDERS);

    let folders = find(&tree, "top")
        .folders()
        .map(|folder| {
            (
                describe_part(Part::Folder(folder)),
                folder.entries().map(describe).collect_vec(),
            )
        })
        .collect_vec();

    assert_eq!(
        folders,
        [
            (
                "top › crates/",
                vec![
                    "top › crates/a/lib.rs",
                    "top › crates/a/main.rs",
                    "top › crates/b/x/y.rs"
                ]
            ),
            (
                "top › crates/a/",
                vec!["top › crates/a/lib.rs", "top › crates/a/main.rs"]
            ),
            ("top › crates/b/", vec!["top › crates/b/x/y.rs"]),
            ("top › crates/b/x/", vec!["top › crates/b/x/y.rs"]),
        ]
        .map(|(folder, entries)| (folder.to_owned(), entries.into_iter().map(str::to_owned).collect_vec()))
    );
}

#[test]
fn a_copied_commit_keeps_its_folders() {
    let source = build(FOLDERS);
    let folders = |tree: &Tree<&'static str>| {
        tree.nodes(Level::Commit)
            .flat_map(|commit| commit.folders())
            .map(|folder| (describe_part(Part::Folder(folder)), folder.entries().len()))
            .collect_vec()
    };

    let mut tree = Tree::builder();
    tree.copy_commit(find(&source, "low"));
    add(&mut tree, &FOLDERS[0]);
    tree.copy_commit(find(&source, "top"));
    let copied = tree.build();

    let mut tree = Tree::builder();
    for index in [1, 0, 0] {
        add(&mut tree, &FOLDERS[index]);
    }

    assert_eq!(folders(&copied), folders(&tree.build()));
}

#[rstest]
#[case::lines_of_a_hunk("top › a.rs › a1 › -1", "top › a.rs › a1 › +1")]
#[case::hunks_of_two_files("top › a.rs › a2", "top › c.rs › c1")]
#[case::a_node_and_a_node_under_it("top › a.rs", "top › a.rs › a1 › +2")]
#[case::a_description_line_and_a_file("top › description › text › +2", "top › a.rs")]
#[case::a_token_and_the_next_line("top › c.rs › c1 › +6 › token 0", "middle › description › text › +1")]
fn nodes_compare_in_document_order(#[case] first: &str, #[case] second: &str) {
    let tree = build(STACK);
    let (first, second) = (find(&tree, first), find(&tree, second));

    assert_eq!(first.cmp_in_document(second), cmp::Ordering::Less);
    assert_eq!(second.cmp_in_document(first), cmp::Ordering::Greater);
    assert_eq!(first.cmp_in_document(first), cmp::Ordering::Equal);
}
