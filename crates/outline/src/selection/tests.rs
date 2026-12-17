use itertools::Itertools;
use jujuba_model::{LineNumber, Side};
use rstest::rstest;

use crate::{
    EntryKey, FileLayout, Folds, Level, LineKey, Moved, Movement, OwnedKey, Selection, SelectionKeys, Step, Tree,
    Within,
    fixture::{
        Commit, FOLDERS, File, Hunk, Outline, STACK, build, change_id, describe, describe_part, find, folds,
        outline_at, repo_path,
    },
};

#[rstest]
#[case::j_at_the_commit_level_selects_the_next_commit("top", Movement::Next, "middle")]
#[case::j_from_the_last_commit_wraps_to_the_first("bottom", Movement::Next, "top")]
#[case::k_from_the_first_commit_wraps_to_the_last("top", Movement::Previous, "bottom")]
#[case::j_from_a_description_selects_the_first_file("top › description", Movement::Next, "top › a.rs")]
#[case::j_from_the_last_file_wraps_to_the_description("top › c.rs", Movement::Next, "top › description")]
#[case::j_from_the_last_hunk_of_a_file_wraps_to_its_first("top › a.rs › a2", Movement::Next, "top › a.rs › a1")]
#[case::j_from_the_last_description_line_wraps_to_the_first(
    "top › description › text › +2",
    Movement::Next,
    "top › description › text › +1"
)]
#[case::j_from_a_line_selects_the_next_line_of_the_hunk("top › a.rs › a1 › -1", Movement::Next, "top › a.rs › a1 › +1")]
#[case::k_from_the_first_line_of_a_hunk_wraps_to_its_last(
    "top › a.rs › a1 › -1",
    Movement::Previous,
    "top › a.rs › a1 › +2"
)]
#[case::j_from_the_last_token_wraps_to_the_first(
    "top › a.rs › a2 › +10 › token 1",
    Movement::Next,
    "top › a.rs › a2 › +10 › token 0"
)]
#[case::h_from_a_description_line_selects_its_hunk(
    "top › description › text › +1",
    Movement::Parent,
    "top › description › text"
)]
#[case::h_from_a_hunk_line_selects_the_hunk("top › a.rs › a1 › -1", Movement::Parent, "top › a.rs › a1")]
#[case::h_from_a_token_selects_its_line("top › c.rs › c1 › +6 › token 0", Movement::Parent, "top › c.rs › c1 › +6")]
#[case::h_on_a_commit_stays("top", Movement::Parent, "top")]
#[case::l_from_a_commit_selects_its_description("middle", Movement::Child, "middle › description")]
#[case::l_from_a_description_selects_its_hunk("top › description", Movement::Child, "top › description › text")]
#[case::l_from_a_description_s_hunk_selects_its_first_line(
    "top › description › text",
    Movement::Child,
    "top › description › text › +1"
)]
#[case::l_from_a_file_without_hunks_stays("top › b.rs", Movement::Child, "top › b.rs")]
#[case::l_from_a_file_selects_its_first_hunk("top › a.rs", Movement::Child, "top › a.rs › a1")]
#[case::l_from_a_line_selects_its_first_token(
    "top › a.rs › a2 › +10",
    Movement::Child,
    "top › a.rs › a2 › +10 › token 0"
)]
#[case::gg_selects_the_first_line_of_the_hunk("top › a.rs › a1 › +2", Movement::First, "top › a.rs › a1 › -1")]
#[case::ge_selects_the_last_hunk_of_the_file("top › a.rs › a1", Movement::Last, "top › a.rs › a2")]
#[case::ge_selects_the_last_line_of_the_description(
    "top › description › text › +1",
    Movement::Last,
    "top › description › text › +2"
)]
#[case::ge_at_the_entry_level_stays_in_the_commit("top › description", Movement::Last, "top › c.rs")]
fn a_movement_selects_its_target(#[case] from: &str, #[case] movement: Movement, #[case] to: &str) {
    let mut outline = outline_at(STACK, from);

    assert_eq!(
        outline.go(movement, false) != Moved::Unchanged,
        from != to,
        "the movement reports whether the selection changed"
    );
    assert_eq!(describe_part(outline.head_part()), to);
}

#[rstest]
#[case::j_within_the_parent(Movement::Next, "top › a.rs › a1", Moved::Changed)]
#[case::j_around_the_end(Movement::Next, "top › a.rs › a2", Moved::Wrapped)]
#[case::k_around_the_start(Movement::Previous, "top › a.rs › a1", Moved::Wrapped)]
#[case::j_on_the_only_child(Movement::Next, "top › c.rs › c1", Moved::Wrapped)]
fn a_movement_around_the_end_of_the_parent_reports_the_wrap(
    #[case] movement: Movement,
    #[case] from: &str,
    #[case] expected: Moved,
) {
    let mut outline = outline_at(STACK, from);

    assert_eq!(outline.go(movement, false), expected);
}

#[test]
fn an_extending_movement_stops_at_the_end_of_the_parent() {
    let mut outline = outline_at(STACK, "top › a.rs › a1");

    assert_eq!(outline.go(Movement::Next, true), Moved::Changed);
    assert_eq!(outline.go(Movement::Next, true), Moved::Unchanged);
    assert_eq!(outline.selected(), ["top › a.rs › a1", "top › a.rs › a2"]);
}

#[test]
fn extend_then_k_past_the_anchor_selects_the_nodes_in_document_order() {
    let mut outline = outline_at(STACK, "top › a.rs › a2");

    outline.go(Movement::Previous, true);

    assert_eq!(outline.selected(), ["top › a.rs › a1", "top › a.rs › a2"]);
    assert_eq!(ends(&outline), ["top › a.rs › a2", "top › a.rs › a1"]);
}

#[test]
fn a_range_of_hunks_across_commits_covers_their_lines_but_not_their_commits() {
    let mut outline = outline_at(STACK, "top › c.rs › c1");

    outline.extend_to(find(outline.tree(), "middle › d.rs › d1").id());

    assert_eq!(
        outline.selected(),
        ["top › c.rs › c1", "middle › description › text", "middle › d.rs › d1"]
    );
    let covers = |path| outline.covers(find(outline.tree(), path).id());
    assert!(covers("top › c.rs › c1 › +6 › token 0"));
    assert!(covers("middle › description › text › +1"));
    assert!(covers("middle › d.rs › d1 › +1"));
    assert!(!covers("middle"));
}

#[test]
fn a_movement_without_extending_collapses_the_range() {
    let mut outline = outline_at(STACK, "top › a.rs › a1 › -1");
    outline.go(Movement::Next, true);

    outline.go(Movement::Next, false);

    assert_eq!(outline.selected(), ["top › a.rs › a1 › +2"]);
}

/// A movement then its opposite leaves the selection exactly as it was, positions included: `h` then `l` on a range
/// without extending, as after leaving extend mode, `l` then `h` where `l` moves the position into the first child, and
/// `j` then `k` after such an `l`.
#[rstest]
#[case::a_range_of_lines("top › a.rs › a1 › -1", &[Movement::Next], true, &[Movement::Parent, Movement::Child])]
#[case::l_then_h_on_a_hunk("top › a.rs › a1", &[], false, &[Movement::Child, Movement::Parent])]
#[case::j_then_k_after_l("top › a.rs › a1", &[Movement::Child], false, &[Movement::Next, Movement::Previous])]
fn a_movement_then_its_opposite_leaves_the_selection_as_it_was(
    #[case] start: &str,
    #[case] setup: &[Movement],
    #[case] extending: bool,
    #[case] movements: &[Movement],
) {
    let mut outline = outline_at(STACK, start);
    for &movement in setup {
        outline.go(movement, extending);
    }

    let before = (outline.keys(), outline.selected());

    for &movement in movements {
        outline.go(movement, false);
    }

    assert_eq!((outline.keys(), outline.selected()), before);
}

#[rstest]
#[case::lines_of_two_hunks_select_both_hunks(
    "top › a.rs › a1 › +2",
    "top › a.rs › a2 › +10",
    ["top › a.rs › a1", "top › a.rs › a2"]
)]
#[case::a_backward_range_stays_backward(
    "top › a.rs › a2 › +10",
    "top › a.rs › a1 › +2",
    ["top › a.rs › a2", "top › a.rs › a1"]
)]
fn extend_then_h_selects_the_parents_of_both_ends(
    #[case] anchor: &str,
    #[case] head: &str,
    #[case] parents: [&str; 2],
) {
    let mut outline = outline_at(STACK, anchor);
    outline.extend_to(find(outline.tree(), head).id());

    outline.go(Movement::Parent, true);

    assert_eq!(ends(&outline), parents);
}

#[test]
fn extend_then_h_and_l_keeps_the_range_of_the_positions() {
    let mut outline = outline_at(STACK, "top › a.rs › a1 › +1");
    outline.go(Movement::Next, true);

    outline.go(Movement::Parent, true);
    assert_eq!(outline.selected(), ["top › a.rs › a1"]);
    outline.go(Movement::Parent, true);
    assert_eq!(outline.selected(), ["top › a.rs"]);
    outline.go(Movement::Child, true);
    outline.go(Movement::Child, true);

    assert_eq!(ends(&outline), ["top › a.rs › a1 › +1", "top › a.rs › a1 › +2"]);
}

#[rstest]
#[case::a_later_hunk_selects_up_to_its_last_line("top › a.rs › a1 › +1", "top › a.rs › a2", "top › a.rs › a2 › +10")]
#[case::the_file_that_holds_the_anchor_selects_from_its_first_line(
    "top › a.rs › a1 › +1",
    "top › a.rs",
    "top › a.rs › a1 › -1"
)]
#[case::the_file_whose_first_line_is_the_anchor_selects_only_the_anchor(
    "top › a.rs › a1 › -1",
    "top › a.rs",
    "top › a.rs › a1 › -1"
)]
#[case::a_later_file_without_hunks_selects_up_to_the_last_line_before_it(
    "top › a.rs › a1 › +1",
    "top › b.rs",
    "top › a.rs › a2 › +10"
)]
#[case::a_token_selects_up_to_its_line(
    "top › a.rs › a1 › +1",
    "top › c.rs › c1 › +6 › token 0",
    "top › c.rs › c1 › +6"
)]
fn a_drag_keeps_the_level_of_the_selection(#[case] anchor: &str, #[case] target: &str, #[case] head: &str) {
    let mut outline = outline_at(STACK, anchor);

    outline.extend_to(find(outline.tree(), target).id());

    assert_eq!(ends(&outline), [anchor, head]);
}

#[rstest]
#[case::the_lines_of_a_hunk("top › a.rs › a1 › +1", ["top › a.rs › a1 › -1", "top › a.rs › a1 › +2"])]
#[case::the_commits_of_the_stack("middle", ["top", "bottom"])]
fn selecting_the_level_selects_the_parents_children_and_no_more(#[case] head: &str, #[case] expected: [&str; 2]) {
    let mut outline = outline_at(STACK, head);

    assert!(outline.select_level());
    assert_eq!(ends(&outline), expected);
    assert!(!outline.select_level(), "the level is selected already");
    assert_eq!(ends(&outline), expected);
}

#[rstest]
#[case::commits(Level::Commit, &["top"])]
#[case::files(Level::Entry, &["top › a.rs", "top › c.rs"])]
#[case::hunks(Level::Hunk, &["top › a.rs › a1", "top › a.rs › a2", "top › c.rs › c1"])]
#[case::lines(
    Level::Line,
    &["top › a.rs › a1 › +1", "top › a.rs › a1 › +2", "top › a.rs › a2 › +10", "top › c.rs › c1 › +5"]
)]
#[case::tokens(Level::Token, &["top › a.rs › a2 › +10 › token 0", "top › a.rs › a2 › +10 › token 1"])]
fn the_nodes_at_a_level_that_a_range_of_lines_covers(#[case] level: Level, #[case] expected: &[&str]) {
    let mut outline = outline_at(STACK, "top › a.rs › a1 › +1");
    outline.extend_to(find(outline.tree(), "top › c.rs › c1 › +5").id());

    assert_eq!(outline.selected_at(level).map(describe).collect_vec(), expected);
}

#[test]
fn a_node_of_another_tree_changes_nothing() {
    let mut outline = outline_at(STACK, "top › a.rs › a2");
    let other = build(STACK);
    let id = find(&other, "top › c.rs › c1").id();

    assert!(!outline.select(id));
    assert!(!outline.extend_to(id));
    assert!(!outline.covers(id));
    assert_eq!(outline.selected(), ["top › a.rs › a2"]);
}

/// Returns the anchor and the head of the selection of `outline`.
fn ends(outline: &Outline) -> [String; 2] {
    [describe(outline.anchor()), describe(outline.head())]
}

/// Returns the paths of the nodes that an outline selects after selecting `path` in `before` and replacing the tree
/// with `after`.
fn restored(before: &[Commit<'_>], path: &str, after: &[Commit<'_>]) -> Vec<String> {
    let mut outline = outline_at(before, path);

    outline.replace_tree(build(after));

    outline.selected()
}

const A2: Hunk<'_> = Hunk {
    key: "a2",
    lines: &["+10 2"],
};

#[test]
fn restoring_keeps_the_selected_hunk_when_hunks_above_it_disappear() {
    let after = &[Commit {
        id: "top",
        description_lines: 2,
        files: &[File {
            path: "a.rs",
            hunks: &[
                A2,
                Hunk {
                    key: "a3",
                    lines: &["+20"],
                },
            ],
        }],
    }];

    assert_eq!(restored(STACK, "top › a.rs › a2", after), ["top › a.rs › a2"]);
}

/// Builds a stack of one commit whose file `a.rs` has one hunk `a2` with `lines`.
fn one_hunk(lines: &[&str]) -> Tree<&'static str> {
    let hunks = [Hunk { key: "a2", lines }];
    let files = [File {
        path: "a.rs",
        hunks: &hunks,
    }];

    build(&[Commit {
        id: "top",
        description_lines: 0,
        files: &files,
    }])
}

/// Returns an outline of `tree` with the node at `path` selected.
fn select_in(tree: Tree<&'static str>, path: &str) -> Outline {
    let mut outline = Outline::new(tree);
    let id = find(outline.tree(), path).id();
    outline.select(id);

    outline
}

#[rstest]
#[case::a_line_keeps_its_row_when_a_line_appears_above_the_hunk(
    &["+20", "+21", "+22", "+23"],
    "+22",
    &["+21", "+22", "+23", "+24"],
    "+23"
)]
#[case::a_line_keeps_its_row_when_ten_lines_appear_above_the_hunk(
    &["+20", "+21", "+22", "+23"],
    "+22",
    &["+30", "+31", "+32", "+33"],
    "+32"
)]
#[case::a_removed_line_keeps_its_row(&["+20", "-21", "+21", "+22"], "-21", &["+21", "-21", "+22", "+23"], "-21")]
#[case::a_token_past_the_end_of_its_line_selects_the_last_token(&["+10 2"], "+10 › token 1", &["+10 1"], "+10 › token 0")]
fn restoring_a_line_or_a_token_of_a_hunk_that_kept_its_key_finds_its_row(
    #[case] lines_before: &[&str],
    #[case] path: &str,
    #[case] lines_after: &[&str],
    #[case] expected: &str,
) {
    let mut outline = select_in(one_hunk(lines_before), &format!("top › a.rs › a2 › {path}"));

    outline.replace_tree(one_hunk(lines_after));

    assert_eq!(outline.selected(), [format!("top › a.rs › a2 › {expected}")]);
}

#[rstest]
#[case::two_added_lines_when_two_lines_appear_above_the_hunk(
    &["+20", "+21", "+22", "+23", "+24", "+25"],
    "+24",
    &["+22", "+23", "+24", "+25", "+26", "+27"],
    ["+26", "+27"]
)]
#[case::a_removed_and_an_added_line_when_both_sides_shift(
    &["+20", "+21", "+22", "-23", "+23", "+24", "+25", "+26"],
    "-23",
    &["+21", "+22", "+23", "-24", "+24", "+25", "+26", "+27"],
    ["-24", "+24"]
)]
fn restoring_a_range_of_lines_of_a_hunk_that_kept_its_key_keeps_its_rows(
    #[case] lines_before: &[&str],
    #[case] anchor: &str,
    #[case] lines_after: &[&str],
    #[case] expected: [&str; 2],
) {
    let mut outline = select_in(one_hunk(lines_before), &format!("top › a.rs › a2 › {anchor}"));
    outline.go(Movement::Next, true);

    outline.replace_tree(one_hunk(lines_after));

    assert_eq!(ends(&outline), expected.map(|line| format!("top › a.rs › a2 › {line}")));
}

/// A stack with several hunks in each file.
const SEVERAL_HUNKS: &[Commit<'_>] = &[
    Commit {
        id: "top",
        description_lines: 1,
        files: &[B_RS, C_RS],
    },
    BOTTOM,
];

const B_RS: File<'_> = File {
    path: "b.rs",
    hunks: &[
        Hunk {
            key: "b1",
            lines: &["+1"],
        },
        Hunk {
            key: "b2",
            lines: &["+2"],
        },
        Hunk {
            key: "b3",
            lines: &["+3"],
        },
    ],
};

const C_RS: File<'_> = File {
    path: "c.rs",
    hunks: &[
        Hunk {
            key: "c1",
            lines: &["+1"],
        },
        Hunk {
            key: "c2",
            lines: &["+2"],
        },
        Hunk {
            key: "c3",
            lines: &["+3"],
        },
    ],
};

const BOTTOM: Commit<'_> = Commit {
    id: "bottom",
    description_lines: 0,
    files: &[File {
        path: "e.rs",
        hunks: &[Hunk {
            key: "e1",
            lines: &["+1"],
        }],
    }],
};

#[rstest]
#[case::a_hunk_of_a_removed_file_selects_the_first_hunk_after_it(
    "top › b.rs › b3",
    &[C_RS],
    "top › c.rs › c1"
)]
#[case::a_hunk_of_a_removed_last_file_selects_the_last_hunk_before_it_in_the_commit(
    "top › c.rs › c1",
    &[B_RS],
    "top › b.rs › b3"
)]
#[case::a_hunk_of_a_file_without_hunks_left_selects_the_last_hunk_before_it_in_the_commit(
    "top › c.rs › c2",
    &[B_RS, File { path: "c.rs", hunks: &[] }],
    "top › b.rs › b3"
)]
#[case::a_removed_file_selects_the_file_that_took_its_place("top › b.rs", &[C_RS], "top › c.rs")]
fn restoring_a_node_of_a_removed_or_emptied_file_selects_the_nearest_node_in_the_commit(
    #[case] path: &str,
    #[case] files: &[File<'_>],
    #[case] expected: &str,
) {
    let after = [
        Commit {
            id: "top",
            description_lines: 1,
            files,
        },
        BOTTOM,
    ];

    assert_eq!(restored(SEVERAL_HUNKS, path, &after), [expected]);
}

/// Returns commits without a description or files, with the change IDs `ids`.
fn commits(ids: &[&'static str]) -> Vec<Commit<'static>> {
    ids.iter()
        .map(|&id| Commit {
            id,
            description_lines: 0,
            files: &[],
        })
        .collect()
}

/// Returns the change IDs `{prefix}00`, `{prefix}01` and so on, for each index in `indices`.
fn numbered(prefix: &str, indices: impl Iterator<Item = usize>) -> Vec<&'static str> {
    indices.map(|index| &*format!("{prefix}{index:02}").leak()).collect()
}

#[rstest]
#[case::with_a_surviving_commit_on_each_side(vec!["top", "middle", "bottom"], "middle", vec!["top", "bottom"], "bottom")]
#[case::when_commits_appeared_above_it(vec!["a", "b", "x", "c"], "x", vec!["n1", "n2", "a", "b", "c"], "c")]
#[case::without_a_surviving_commit_before_it(vec!["x", "a", "b"], "x", vec!["n1", "n2", "a", "b"], "a")]
#[case::whose_nearest_surviving_commits_are_17_away(
    numbered("c", 0..40),
    "c20",
    [numbered("n", 0..25), numbered("c", (0..4).chain(37..40))].concat(),
    "c37"
)]
fn restoring_a_removed_commit_selects_the_commit_that_took_its_place(
    #[case] before: Vec<&'static str>,
    #[case] selected: &str,
    #[case] after: Vec<&'static str>,
    #[case] expected: &str,
) {
    assert_eq!(restored(&commits(&before), selected, &commits(&after)), [expected]);
}

#[test]
fn restoring_onto_an_empty_stack_selects_the_root() {
    assert_eq!(restored(STACK, "top › a.rs › a2 › +10 › token 0", &[]), ["root"]);
}

#[rstest]
#[case::the_later_one(&["a", "same", "b", "same"], 3, &["same", "a", "b", "c", "same"], 4)]
#[case::the_earlier_one(&["a", "b", "same"], 2, &["x", "same", "y", "z", "same"], 1)]
fn restoring_among_commits_with_the_same_change_id_selects_the_nearest_one(
    #[case] before: &[&'static str],
    #[case] selected: usize,
    #[case] after: &[&'static str],
    #[case] expected: usize,
) {
    let mut outline = Outline::new(build(&commits(before)));
    let id = outline
        .tree()
        .nodes(Level::Commit)
        .nth(selected)
        .expect("the stack has the selected commit")
        .id();
    outline.select(id);

    outline.replace_tree(build(&commits(after)));

    assert_eq!(outline.head().index_in_parent(), expected);
}

#[test]
fn restoring_keeps_a_range() {
    let mut outline = outline_at(STACK, "top › a.rs › a1");
    outline.go(Movement::Next, true);

    outline.replace_tree(build(STACK));

    assert_eq!(ends(&outline), ["top › a.rs › a1", "top › a.rs › a2"]);
}

#[test]
fn any_keys_lead_to_a_selection() {
    let mut outline = Outline::new(build(STACK));
    let keys = SelectionKeys {
        // A path that starts below the commits.
        anchor: vec![Step {
            key: OwnedKey::Line(LineKey {
                side: Side::Old,
                number: LineNumber::from_index(98),
            }),
            index_in_parent: Some(0),
        }],
        // A commit that doesn't exist, followed by a token without its line.
        head: vec![
            Step {
                key: OwnedKey::Commit(change_id("gone")),
                index_in_parent: Some(5),
            },
            Step {
                key: OwnedKey::Token(7),
                index_in_parent: Some(3),
            },
        ],
        level: Level::Token,
        ranges: Vec::new(),
    };

    outline.restore(&keys);

    assert!(outline.selected_nodes().next().is_some());
}

#[test]
fn restoring_a_line_of_a_rewritten_hunk_finds_it_in_another_hunk_of_the_file() {
    let before = &[Commit {
        id: "top",
        description_lines: 0,
        files: &[File {
            path: "a.rs",
            hunks: &[
                Hunk {
                    key: "a1",
                    lines: &["+1", "+2"],
                },
                A2,
            ],
        }],
    }];
    let after = &[Commit {
        id: "top",
        description_lines: 0,
        files: &[File {
            path: "a.rs",
            hunks: &[
                Hunk {
                    key: "a0",
                    lines: &["+1"],
                },
                Hunk {
                    key: "a1 moved",
                    lines: &["+3", "+4"],
                },
                Hunk {
                    key: "a2 grown",
                    lines: &["+10", "+11"],
                },
            ],
        }],
    }];

    assert_eq!(
        restored(before, "top › a.rs › a2 › +10", after),
        ["top › a.rs › a2 grown › +10"]
    );
}

#[test]
fn restoring_a_rewritten_hunk_selects_the_hunk_after_its_nearest_surviving_sibling() {
    let before = &[Commit {
        id: "top",
        description_lines: 0,
        files: &[File {
            path: "a.rs",
            hunks: &[
                Hunk {
                    key: "a1",
                    lines: &["+1", "+2"],
                },
                A2,
            ],
        }],
    }];
    let after = &[Commit {
        id: "top",
        description_lines: 0,
        files: &[File {
            path: "a.rs",
            hunks: &[
                Hunk {
                    key: "a0",
                    lines: &["+1"],
                },
                Hunk {
                    key: "a1",
                    lines: &["+3", "+4"],
                },
                Hunk {
                    key: "a2 grown",
                    lines: &["+10", "+11"],
                },
            ],
        }],
    }];

    assert_eq!(restored(before, "top › a.rs › a2", after), ["top › a.rs › a2 grown"]);
}

#[test]
fn restoring_a_hunk_of_a_removed_file_when_files_appeared_before_it_selects_a_hunk_of_a_file_next_to_it() {
    const H: &[Hunk<'_>] = &[Hunk {
        key: "h",
        lines: &["+1"],
    }];
    let file = |path| File { path, hunks: H };
    let x_rs = File {
        path: "x.rs",
        hunks: &[Hunk {
            key: "x1",
            lines: &["+1"],
        }],
    };
    let before = [Commit {
        id: "top",
        description_lines: 0,
        files: &[file("m.rs"), x_rs, file("z.rs")],
    }];
    let after = [Commit {
        id: "top",
        description_lines: 0,
        files: &[file("a.rs"), file("b.rs"), file("m.rs"), file("z.rs")],
    }];

    assert_eq!(restored(&before, "top › x.rs › x1", &after), ["top › z.rs › h"]);
}

#[test]
fn restoring_a_rewritten_hunk_selects_the_hunk_before_its_nearest_surviving_sibling_after_it() {
    let before = [Commit {
        id: "top",
        description_lines: 0,
        files: &[File {
            path: "a.rs",
            hunks: &[
                Hunk {
                    key: "h1",
                    lines: &["+1"],
                },
                Hunk {
                    key: "h2",
                    lines: &["+5"],
                },
            ],
        }],
    }];
    let after = [Commit {
        id: "top",
        description_lines: 0,
        files: &[File {
            path: "a.rs",
            hunks: &[
                Hunk {
                    key: "n",
                    lines: &["+1"],
                },
                Hunk {
                    key: "h1 rewritten",
                    lines: &["+3"],
                },
                Hunk {
                    key: "h2",
                    lines: &["+7"],
                },
            ],
        }],
    }];

    assert_eq!(
        restored(&before, "top › a.rs › h1", &after),
        ["top › a.rs › h1 rewritten"]
    );
}

/// A file whose hunks don't hold its line +21.
const GAP: &[Commit<'_>] = &[Commit {
    id: "top",
    description_lines: 1,
    files: &[File {
        path: "a.rs",
        hunks: &[
            Hunk {
                key: "a1",
                lines: &["+1", "+2"],
            },
            Hunk {
                key: "a2",
                lines: &["+20", "+22"],
            },
        ],
    }],
}];

/// Returns the step of a path built from `key` alone.
fn key_step(key: OwnedKey<&'static str>) -> Step<&'static str> {
    Step {
        key,
        index_in_parent: None,
    }
}

/// Returns the path of a comment on the added line `number` of `a.rs` in `top`, which doesn't know the hunk.
fn comment_line_path(number: u32) -> Vec<Step<&'static str>> {
    vec![
        key_step(OwnedKey::Commit(change_id("top"))),
        key_step(OwnedKey::Entry(EntryKey::File(repo_path("a.rs")))),
        key_step(OwnedKey::Line(LineKey {
            side: Side::New,
            number: LineNumber::from_index(number - 1),
        })),
    ]
}

#[test]
fn a_comment_range_over_two_hunks_selects_its_lines() {
    let mut outline = Outline::new(build(GAP));

    let restored = outline.restore(&SelectionKeys {
        anchor: comment_line_path(2),
        head: comment_line_path(20),
        level: Level::Line,
        ranges: Vec::new(),
    });

    assert_eq!(ends(&outline), ["top › a.rs › a1 › +2", "top › a.rs › a2 › +20"]);
    assert!(restored.anchor_found && restored.head_found);
}

#[test]
fn a_comment_line_that_is_gone_selects_the_line_with_the_nearest_number_and_says_so() {
    let mut outline = Outline::new(build(GAP));

    let restored = outline.restore(&SelectionKeys {
        anchor: comment_line_path(21),
        head: comment_line_path(21),
        level: Level::Line,
        ranges: Vec::new(),
    });

    assert_eq!(outline.selected(), ["top › a.rs › a2 › +20"]);
    assert!(!restored.anchor_found && !restored.head_found);
}

#[rstest]
#[case::a_token_of_the_line(1, true)]
#[case::a_token_past_the_end_of_the_line(7, false)]
fn a_token_key_past_the_end_of_its_line_without_an_index_selects_the_last_token(
    #[case] token: usize,
    #[case] found: bool,
) {
    let mut outline = Outline::new(build(STACK));
    let path = vec![
        key_step(OwnedKey::Commit(change_id("top"))),
        key_step(OwnedKey::Entry(EntryKey::File(repo_path("a.rs")))),
        key_step(OwnedKey::Hunk("a2")),
        key_step(OwnedKey::Line(LineKey {
            side: Side::New,
            number: LineNumber::from_index(9),
        })),
        key_step(OwnedKey::Token(token)),
    ];

    let restored = outline.restore(&SelectionKeys {
        anchor: path.clone(),
        head: path,
        level: Level::Token,
        ranges: Vec::new(),
    });

    assert_eq!(outline.selected(), ["top › a.rs › a2 › +10 › token 1"]);
    assert_eq!(restored.head_found, found);
}

/// `h` forgets a position that `l` selects anyway, such as `+10`, the first line of its hunk, and `l` comes back to it
/// all the same. It keeps a later line, such as `+2`, which `L` comes back to.
#[rstest]
#[case::h_and_l("top › a.rs › a2 › +10", &[Movement::Parent; 4], &[Movement::Child; 3])]
#[case::h_and_capital_l("top › a.rs › a1 › +2", &[Movement::Parent; 4], &[Movement::Position])]
fn going_up_and_down_comes_back_to_the_same_node(
    #[case] start: &str,
    #[case] up: &[Movement],
    #[case] down: &[Movement],
) {
    let mut outline = outline_at(STACK, start);
    for &movement in up {
        outline.go(movement, false);
    }

    assert_eq!(outline.selected(), ["top"]);

    for &movement in down {
        outline.go(movement, false);
    }

    assert_eq!(outline.selected(), [start]);
}

#[test]
fn j_moves_the_position_so_that_l_selects_the_first_child_of_the_new_node() {
    let mut outline = outline_at(STACK, "top › a.rs › a2");
    outline.go(Movement::Parent, false);
    outline.go(Movement::Previous, false);
    outline.go(Movement::Next, false);

    outline.go(Movement::Child, false);

    assert_eq!(outline.selected(), ["top › a.rs › a1"]);
}

#[test]
fn a_new_tree_keeps_the_position_below_the_level() {
    let mut outline = outline_at(STACK, "top › a.rs › a2");
    outline.go(Movement::Parent, false);

    outline.replace_tree(build(STACK));
    outline.go(Movement::Child, false);

    assert_eq!(outline.selected(), ["top › a.rs › a2"]);
}

#[test]
fn the_path_of_a_node_finds_it_in_a_new_tree_and_a_gone_one_finds_the_nearest() {
    let outline = outline_at(STACK, "middle › d.rs › d1 › +1");
    let path = Step::path(outline.head()).collect_vec();
    let mut reloaded = outline_at(STACK, "top");
    reloaded.replace_tree(build(STACK));

    assert_eq!(describe(reloaded.find_path(&path)), "middle › d.rs › d1 › +1");

    let gone = vec![Step {
        key: OwnedKey::Commit(change_id("gone")),
        index_in_parent: Some(1),
    }];
    assert_eq!(describe(reloaded.find_path(&gone)), "middle");
}

#[rstest]
#[case::h_stops_at_the_top_level("top › a.rs", Movement::Parent, "top › a.rs")]
#[case::h_from_a_line_goes_to_the_top_level("top › a.rs › a1 › -1", Movement::Parent, "top › a.rs › a1")]
fn the_movements_stay_within_their_bound(#[case] from: &str, #[case] movement: Movement, #[case] to: &str) {
    let tree = build(STACK);
    let mut selection = Selection::node(find(&tree, from));

    selection.go(Within::Node(find(&tree, "top")), &Folds::default(), movement, false);

    assert_eq!(describe(selection.head(&tree)), to);
}

#[rstest]
#[case::j_from_a_file_selects_the_folder_after_it(&[], "top › Cargo.toml", Movement::Next, "top › crates/")]
#[case::j_from_an_open_folder_selects_the_folder_inside_it(&[], "top › crates/", Movement::Next, "top › crates/a/")]
#[case::j_from_an_open_folder_selects_its_first_file(&[], "top › crates/a/", Movement::Next, "top › crates/a/lib.rs")]
#[case::j_from_the_last_file_of_a_folder_leaves_it(&[], "top › crates/a/main.rs", Movement::Next, "top › crates/b/")]
#[case::j_from_a_file_in_nested_folders_leaves_them(&[], "top › crates/b/x/y.rs", Movement::Next, "top › z.rs")]
#[case::j_steps_over_a_closed_folder(&["crates"], "top › crates/", Movement::Next, "top › z.rs")]
#[case::j_steps_over_a_closed_folder_inside_an_open_one(
    &["crates/a"],
    "top › crates/a/",
    Movement::Next,
    "top › crates/b/"
)]
#[case::k_selects_a_closed_folder_as_one_row(&["crates"], "top › z.rs", Movement::Previous, "top › crates/")]
#[case::k_selects_a_closed_folder_inside_an_open_one(
    &["crates/a"],
    "top › crates/b/",
    Movement::Previous,
    "top › crates/a/"
)]
#[case::k_from_the_first_file_of_a_folder_selects_the_folder(
    &[],
    "top › crates/a/lib.rs",
    Movement::Previous,
    "top › crates/a/"
)]
#[case::k_from_a_folder_selects_the_folder_that_starts_with_it(
    &[],
    "top › crates/a/",
    Movement::Previous,
    "top › crates/"
)]
#[case::k_from_the_description_of_one_commit_wraps_to_the_last_row(
    &[],
    "top › description",
    Movement::Previous,
    "top › z.rs"
)]
#[case::j_from_the_last_row_wraps_to_the_description(&[], "top › z.rs", Movement::Next, "top › description")]
#[case::gg_selects_the_description(&[], "top › z.rs", Movement::First, "top › description")]
#[case::ge_selects_the_closed_folder_that_holds_the_last_file(&["src"], "low › description", Movement::Last, "low › src/")]
fn a_movement_at_the_entry_level_goes_through_the_rows(
    #[case] closed: &[&str],
    #[case] from: &str,
    #[case] movement: Movement,
    #[case] to: &str,
) {
    let mut outline = Outline::new(build(FOLDERS));
    outline.folds = folds(closed);
    outline.select_part(from);

    outline.go(movement, false);

    assert_eq!(describe_part(outline.head_part()), to);
}

#[test]
fn a_flat_list_has_no_directories() {
    let tree = build(FOLDERS);
    let mut flat = folds(&["crates"]);
    flat.set_layout(FileLayout::Flat);

    let rows = flat.rows(find(&tree, "top")).map(describe_part).collect_vec();

    assert_eq!(
        rows,
        [
            "top › description",
            "top › Cargo.toml",
            "top › crates/a/lib.rs",
            "top › crates/a/main.rs",
            "top › crates/b/x/y.rs",
            "top › z.rs",
        ]
    );
}

#[rstest]
#[case::a_folder_selects_the_folders_inside_it("top › crates/", &["top › crates/", "top › crates/a/", "top › crates/b/", "top › crates/b/x/"])]
#[case::the_only_file_of_folders_selects_none_of_them("top › crates/b/x/y.rs", &[])]
#[case::a_folder_selects_none_that_hold_it("top › crates/b/", &["top › crates/b/", "top › crates/b/x/"])]
fn a_selection_holds_the_folders_that_it_selects(#[case] part: &str, #[case] expected: &[&str]) {
    let mut outline = Outline::new(build(FOLDERS));

    outline.select_part(part);

    assert_eq!(outline.selected_folders(), expected);
}

#[test]
fn a_folder_selects_its_entries() {
    let mut outline = Outline::new(build(FOLDERS));

    outline.select_part("top › crates/a/");

    assert_eq!(outline.selected(), ["top › crates/a/lib.rs", "top › crates/a/main.rs"]);
}

#[test]
fn extending_from_a_file_over_rows_selects_the_entries_and_the_whole_folders_between() {
    let mut outline = Outline::new(build(FOLDERS));
    outline.select_part("top › Cargo.toml");

    outline.go(Movement::Next, true);
    outline.go(Movement::Next, true);

    assert_eq!(
        outline.selected(),
        ["top › Cargo.toml", "top › crates/a/lib.rs", "top › crates/a/main.rs"]
    );
    assert_eq!(outline.selected_folders(), ["top › crates/a/"]);
}

#[test]
fn selecting_the_entry_level_selects_every_row() {
    let mut outline = Outline::new(build(FOLDERS));
    outline.select_part("top › z.rs");

    outline.select_level();

    assert_eq!(outline.selected().len(), 6);
    assert_eq!(
        outline.selected_folders(),
        [
            "top › crates/",
            "top › crates/a/",
            "top › crates/b/",
            "top › crates/b/x/"
        ]
    );
}

#[test]
fn l_from_a_folder_selects_the_first_child_of_its_first_entry() {
    let mut outline = Outline::new(build(FOLDERS));
    outline.select_part("top › crates/a/");

    outline.go(Movement::Child, false);

    assert_eq!(describe(outline.head()), "top › crates/a/lib.rs › l1");
}

#[test]
fn a_selected_folder_survives_a_new_tree() {
    let mut outline = Outline::new(build(FOLDERS));
    outline.select_part("top › crates/a/");

    let restored = outline.replace_tree(build(FOLDERS));

    assert_eq!(describe_part(outline.head_part()), "top › crates/a/");
    assert!(restored.head_found);
}

#[test]
fn a_selected_folder_that_is_gone_gives_way_to_the_entry_in_its_place() {
    let mut outline = Outline::new(build(FOLDERS));
    outline.select_part("top › crates/a/");
    let without_folder = [Commit {
        files: &[FOLDERS[0].files[0], FOLDERS[0].files[3], FOLDERS[0].files[4]],
        ..FOLDERS[0]
    }];

    let restored = outline.replace_tree(build(&without_folder));

    assert_eq!(describe_part(outline.head_part()), "top › crates/b/x/y.rs");
    assert!(!restored.head_found);
}

/// The entries of `STACK`'s top commit that the tests of movements within entries move within: from its description
/// to `c.rs`, which hold `b.rs`, a file without hunks, as a file is while its diff isn't ready.
const ENTRIES: [&str; 2] = ["top › description", "top › c.rs"];

/// The selection of the entries [`ENTRIES`] of `tree`.
fn entries(tree: &Tree<&'static str>) -> Selection {
    Selection::between(find(tree, ENTRIES[0]), find(tree, ENTRIES[1]))
}

#[rstest]
#[case::j_from_the_last_hunk_of_a_file_selects_the_next_entry_which_stands_as_a_hunk(
    "top › a.rs › a2",
    Movement::Next,
    "top › b.rs",
    Moved::Changed
)]
#[case::j_from_an_entry_without_hunks_selects_the_first_hunk_of_the_next_entry(
    "top › b.rs",
    Movement::Next,
    "top › c.rs › c1",
    Moved::Changed
)]
#[case::j_from_the_description_s_hunk_selects_the_first_hunk_after_it(
    "top › description › text",
    Movement::Next,
    "top › a.rs › a1",
    Moved::Changed
)]
#[case::k_from_the_first_hunk_selects_the_description_s_hunk_before_it(
    "top › a.rs › a1",
    Movement::Previous,
    "top › description › text",
    Moved::Changed
)]
#[case::j_from_the_last_hunk_wraps_to_the_first_hunk(
    "top › c.rs › c1",
    Movement::Next,
    "top › description › text",
    Moved::Wrapped
)]
#[case::h_from_a_hunk_stays("top › a.rs › a1", Movement::Parent, "top › a.rs › a1", Moved::Unchanged)]
#[case::h_from_a_description_line_selects_its_hunk(
    "top › description › text › +2",
    Movement::Parent,
    "top › description › text",
    Moved::Changed
)]
#[case::j_from_a_line_stays_in_its_hunk("top › a.rs › a1 › +2", Movement::Next, "top › a.rs › a1 › -1", Moved::Wrapped)]
fn the_movements_within_entries_go_through_the_hunks_of_all_of_them(
    #[case] from: &str,
    #[case] movement: Movement,
    #[case] to: &str,
    #[case] moved: Moved,
) {
    let tree = build(STACK);
    let entries = entries(&tree);
    let mut selection = Selection::node(find(&tree, from));

    let result = selection.go(
        Within::Entries {
            tree: &tree,
            entries: &entries,
        },
        &Folds::default(),
        movement,
        false,
    );

    assert_eq!(selection.nodes(&tree).map(describe).collect_vec(), [to]);
    assert_eq!(result, moved);
}

#[test]
fn a_range_within_entries_selects_their_hunks_from_one_end_to_the_other() {
    let tree = build(STACK);
    let entries = entries(&tree);
    let within = Within::Entries {
        tree: &tree,
        entries: &entries,
    };
    let mut selection = Selection::first_in(within).expect("the entries have hunks");

    for _ in 0..4 {
        selection.go(within, &Folds::default(), Movement::Next, true);
    }

    let range = selection.nodes(&tree).map(describe).collect_vec();
    let (restored, _) = Selection::restore(&tree, &selection.keys(&tree));
    selection.select_level(within, &Folds::default());
    let all = selection.nodes(&tree).map(describe).collect_vec();

    // The files without hunks, which count as hunks, come first.
    assert_eq!(
        range,
        [
            "top › b.rs",
            "top › description › text",
            "top › a.rs › a1",
            "top › a.rs › a2",
            "top › c.rs › c1"
        ]
    );
    assert_eq!(restored.nodes(&tree).map(describe).collect_vec(), range);
    assert_eq!(all, range);
    assert_eq!(selection.level(), Level::Hunk);
}

/// When a hunk-level selection spans a hunkless file (either in the middle or at an endpoint) and a reload gives that
/// file hunks, carrying the selection expands the former `Entry` span into its new `Hunk` spans so `ranges` stays
/// disjoint and `count()` matches the selected hunks.
#[test]
fn carrying_a_mixed_hunk_selection_expands_hunkless_files_that_gained_hunks() {
    let hunk = |key| Hunk { key, lines: &["+1"] };
    let old = build(&[Commit {
        id: "top",
        description_lines: 0,
        files: &[
            File {
                path: "a.rs",
                hunks: &[hunk("a1")],
            },
            File {
                path: "b.rs",
                hunks: &[],
            },
            File {
                path: "c.rs",
                hunks: &[hunk("c1")],
            },
        ],
    }]);
    let new = build(&[Commit {
        id: "top",
        description_lines: 0,
        files: &[
            File {
                path: "a.rs",
                hunks: &[hunk("a1")],
            },
            File {
                path: "b.rs",
                hunks: &[hunk("b1"), hunk("b2")],
            },
            File {
                path: "c.rs",
                hunks: &[hunk("c1")],
            },
        ],
    }]);

    let all_entries = Selection::between(find(&old, "top › a.rs"), find(&old, "top › c.rs"));
    let within = Within::Entries {
        tree: &old,
        entries: &all_entries,
    };

    // Case 1: hunkless `b.rs` in the middle between `a.rs` and `c.rs`.
    let mut middle = Selection::first_in(within).expect("the entries have hunks");
    middle.go(within, &Folds::default(), Movement::Next, true);
    middle.go(within, &Folds::default(), Movement::Next, true);
    assert_eq!(middle.count(), 3);

    let (carried_middle, _) = middle.carry(&old, &new);
    assert_eq!(carried_middle.count(), 4);
    assert_eq!(
        carried_middle.nodes(&new).map(describe).collect_vec(),
        [
            "top › a.rs › a1",
            "top › b.rs › b1",
            "top › b.rs › b2",
            "top › c.rs › c1"
        ]
    );

    // Case 2: hunkless `b.rs` at the anchor endpoint extending to `c.rs`.
    let mut endpoint = Selection::first_in(within).expect("the entries have hunks");
    endpoint.go(within, &Folds::default(), Movement::Next, false);
    endpoint.go(within, &Folds::default(), Movement::Next, true);
    assert_eq!(endpoint.count(), 2);

    let (carried_endpoint, _) = endpoint.carry(&old, &new);
    assert_eq!(carried_endpoint.count(), 3);
    assert_eq!(
        carried_endpoint.nodes(&new).map(describe).collect_vec(),
        ["top › b.rs › b1", "top › b.rs › b2", "top › c.rs › c1"]
    );
    assert_eq!(describe(carried_endpoint.anchor(&new)), "top › b.rs › b1");
    assert_eq!(describe(carried_endpoint.head(&new)), "top › c.rs › c1");
}

#[test]
fn carrying_all_hunkless_multi_entry_selection_keeps_hunk_level_and_all_hunks() {
    let hunk = |key| Hunk { key, lines: &["+1"] };
    let old = build(&[Commit {
        id: "top",
        description_lines: 0,
        files: &[
            File {
                path: "a.rs",
                hunks: &[],
            },
            File {
                path: "b.rs",
                hunks: &[],
            },
        ],
    }]);
    let half = build(&[Commit {
        id: "top",
        description_lines: 0,
        files: &[
            File {
                path: "a.rs",
                hunks: &[hunk("a1"), hunk("a2")],
            },
            File {
                path: "b.rs",
                hunks: &[],
            },
        ],
    }]);
    let full = build(&[Commit {
        id: "top",
        description_lines: 0,
        files: &[
            File {
                path: "a.rs",
                hunks: &[hunk("a1"), hunk("a2")],
            },
            File {
                path: "b.rs",
                hunks: &[hunk("b1"), hunk("b2")],
            },
        ],
    }]);

    let all_entries = Selection::between(find(&old, "top › a.rs"), find(&old, "top › b.rs"));
    let within = Within::Entries {
        tree: &old,
        entries: &all_entries,
    };
    let mut selection = Selection::first_in(within).expect("the entries have hunks");
    selection.go(within, &Folds::default(), Movement::Next, true);
    assert_eq!(selection.level(), Level::Hunk);
    assert_eq!(selection.count(), 2);

    // Staggered arrival: `a.rs` diffs first, then `b.rs`.
    let (carried_half, _) = selection.carry(&old, &half);
    assert_eq!(carried_half.level(), Level::Hunk);
    assert_eq!(carried_half.count(), 3);
    assert_eq!(describe(carried_half.anchor(&half)), "top › a.rs › a1");
    assert_eq!(describe(carried_half.head(&half)), "top › b.rs");

    let (carried_staggered, _) = carried_half.carry(&half, &full);
    assert_eq!(carried_staggered.level(), Level::Hunk);
    assert_eq!(carried_staggered.count(), 4);
    assert_eq!(describe(carried_staggered.anchor(&full)), "top › a.rs › a1");
    assert_eq!(describe(carried_staggered.head(&full)), "top › b.rs › b2");

    // Simultaneous arrival: both files diff in the same tree rebuild.
    let (carried_full, _) = selection.carry(&old, &full);
    assert_eq!(carried_full.level(), Level::Hunk);
    assert_eq!(carried_full.count(), 4);
    assert_eq!(describe(carried_full.anchor(&full)), "top › a.rs › a1");
    assert_eq!(describe(carried_full.head(&full)), "top › b.rs › b2");
}

#[test]
fn expanding_trailing_hunkless_endpoint_moves_end_to_last_hunk() {
    let hunk = |key| Hunk { key, lines: &["+1"] };
    let old = build(&[Commit {
        id: "top",
        description_lines: 0,
        files: &[
            File {
                path: "a.rs",
                hunks: &[hunk("a1")],
            },
            File {
                path: "b.rs",
                hunks: &[],
            },
        ],
    }]);
    let new = build(&[Commit {
        id: "top",
        description_lines: 0,
        files: &[
            File {
                path: "a.rs",
                hunks: &[hunk("a1")],
            },
            File {
                path: "b.rs",
                hunks: &[hunk("b1"), hunk("b2")],
            },
        ],
    }]);
    let without_a = build(&[Commit {
        id: "top",
        description_lines: 0,
        files: &[File {
            path: "b.rs",
            hunks: &[hunk("b1"), hunk("b2")],
        }],
    }]);

    let old_entries = Selection::between(find(&old, "top › a.rs"), find(&old, "top › b.rs"));
    let old_within = Within::Entries {
        tree: &old,
        entries: &old_entries,
    };

    // Forward selection: `a1` .. hunkless `b.rs`.
    let mut forward = Selection::first_in(old_within).expect("the entries have hunks");
    forward.go(old_within, &Folds::default(), Movement::Next, true);

    let (mut carried, _) = forward.carry(&old, &new);
    assert_eq!(carried.count(), 3);
    assert_eq!(describe(carried.anchor(&new)), "top › a.rs › a1");
    assert_eq!(describe(carried.head(&new)), "top › b.rs › b2");

    let new_entries = Selection::between(find(&new, "top › a.rs"), find(&new, "top › b.rs"));
    let new_within = Within::Entries {
        tree: &new,
        entries: &new_entries,
    };
    let mut shrunk = carried.clone();
    shrunk.go(new_within, &Folds::default(), Movement::Previous, true);
    assert_eq!(describe(shrunk.head(&new)), "top › b.rs › b1");
    assert_eq!(shrunk.count(), 2);

    carried.go(new_within, &Folds::default(), Movement::Child, false);
    assert_eq!(carried.at(&new, Level::Hunk).count(), 3);

    // Removing `a.rs` while `b.rs` gains hunks keeps `ends()` spanning `b1..=b2` for both `carry` and `restore`.
    let (carried_without_a, _) = forward.carry(&old, &without_a);
    assert_eq!(carried_without_a.count(), 2);
    assert_eq!(
        carried_without_a.ends(&without_a).0.id(),
        find(&without_a, "top › b.rs › b1").id()
    );
    assert_eq!(
        carried_without_a.ends(&without_a).1.id(),
        find(&without_a, "top › b.rs › b2").id()
    );

    let (restored_without_a, _) = Selection::restore(&without_a, &forward.keys(&old));
    assert_eq!(restored_without_a.count(), 2);
    assert_eq!(describe(restored_without_a.ends(&without_a).0), "top › b.rs › b1");
    assert_eq!(describe(restored_without_a.ends(&without_a).1), "top › b.rs › b2");

    // Backward selection: hunkless `b.rs` .. `a1`.
    let mut backward = Selection::first_in(old_within).expect("the entries have hunks");
    backward.go(old_within, &Folds::default(), Movement::Next, false);
    backward.go(old_within, &Folds::default(), Movement::Previous, true);

    let (carried_back, _) = backward.carry(&old, &new);
    assert_eq!(carried_back.count(), 3);
    assert_eq!(describe(carried_back.anchor(&new)), "top › b.rs › b2");
    assert_eq!(describe(carried_back.head(&new)), "top › a.rs › a1");

    let (carried_back_without_a, _) = backward.carry(&old, &without_a);
    assert_eq!(carried_back_without_a.count(), 2);
    assert_eq!(describe(carried_back_without_a.anchor(&without_a)), "top › b.rs › b2");
    assert_eq!(describe(carried_back_without_a.head(&without_a)), "top › b.rs › b1");
}

#[test]
fn removing_hunkless_endpoint_does_not_expand_partially_selected_neighbor() {
    let hunk = |key| Hunk { key, lines: &["+1"] };
    let old = build(&[Commit {
        id: "top",
        description_lines: 0,
        files: &[
            File {
                path: "b.rs",
                hunks: &[],
            },
            File {
                path: "c.rs",
                hunks: &[hunk("c1"), hunk("c2")],
            },
        ],
    }]);
    let new = build(&[Commit {
        id: "top",
        description_lines: 0,
        files: &[File {
            path: "c.rs",
            hunks: &[hunk("c1"), hunk("c2")],
        }],
    }]);

    let entries = Selection::between(find(&old, "top › b.rs"), find(&old, "top › c.rs"));
    let within = Within::Entries {
        tree: &old,
        entries: &entries,
    };
    let mut selection = Selection::first_in(within).expect("the entries have hunks");
    selection.go(within, &Folds::default(), Movement::Next, true);
    assert_eq!(selection.count(), 2);

    let (carried, _) = selection.carry(&old, &new);
    assert_eq!(carried.count(), 1);
    assert_eq!(describe(carried.anchor(&new)), "top › c.rs › c1");
    assert_eq!(describe(carried.head(&new)), "top › c.rs › c1");

    let (restored, _) = Selection::restore(&new, &selection.keys(&old));
    assert_eq!(restored.count(), 1);
    assert_eq!(describe(restored.anchor(&new)), "top › c.rs › c1");
    assert_eq!(describe(restored.head(&new)), "top › c.rs › c1");
}
