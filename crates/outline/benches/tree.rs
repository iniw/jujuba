//! Benchmarks of the work that the app does on each reload and each key press.
//!
//! Most of them use a stack as large as an agent's longest session is likely to produce: 500 commits, each with a
//! description of 3 lines and 10 files of 10 hunks of 4 lines. That makes 5,000 files, 50,000 hunks and 201,500
//! lines, and, where the lines have tokens, 8 tokens per line of a hunk. The others use a stack with very wide nodes:
//! a commit with 5,000 one-line files and a file with a hunk of 100,000 lines.

use std::collections::HashSet;

use divan::Bencher;
use model::{ChangeId, HunkId, LineNumber, RepoPath, Side};
use outline::{
    Folds, Key, Level, LineKey, Movement, Node, OwnedKey, Selection, SelectionKeys, Tree, TreeBuilder, Within,
};

const COMMITS: usize = 500;
const DESCRIPTION_LINES: u32 = 3;
const FILES_PER_COMMIT: usize = 10;
const HUNKS_PER_FILE: u32 = 10;
const LINES_PER_HUNK: u32 = 4;
const TOKENS_PER_LINE: u32 = 8;

const WIDE_FILES: usize = 5_000;
const LONG_HUNK_LINES: u32 = 100_000;

fn main() {
    divan::main();
}

/// The keys of the commits and files, which the app owns and clones into each tree.
struct Keys {
    change_ids: Vec<ChangeId>,
    paths: Vec<RepoPath>,
}

impl Keys {
    fn new() -> Self {
        Self {
            change_ids: (0..COMMITS).map(change_id).collect(),
            paths: (0..FILES_PER_COMMIT)
                .map(|file| RepoPath::new(format!("src/module/file{file}.rs")).expect("the path is valid"))
                .collect(),
        }
    }

    fn build(&self, tokens_per_line: u32) -> Tree<HunkId> {
        self.fill(Tree::builder(), tokens_per_line)
    }

    fn fill(&self, mut tree: TreeBuilder<HunkId>, tokens_per_line: u32) -> Tree<HunkId> {
        let mut hunk_key = 0;
        for change_id in &self.change_ids {
            let mut commit = tree.commit(change_id.clone());
            hunk_key += 1;
            let mut description = commit.description(change_id.clone(), HunkId::from(hunk_key));
            for index in 0..DESCRIPTION_LINES {
                description.line(added_line_key(index));
            }

            let mut files = commit.files();
            for path in &self.paths {
                let mut file = files.file(path.clone());
                for _ in 0..HUNKS_PER_FILE {
                    hunk_key += 1;
                    let mut hunk = file.hunk(HunkId::from(hunk_key));
                    for index in 0..LINES_PER_HUNK {
                        hunk.line(added_line_key(index)).tokens(tokens_per_line);
                    }
                }
            }
        }

        tree.build()
    }
}

/// Builds a stack of one commit with 5,000 files of one hunk of one line each, followed by a file with a hunk of
/// 100,000 lines.
fn build_wide() -> Tree<HunkId> {
    let mut tree = Tree::builder();
    let mut files = tree.commit(change_id(0)).files();
    for index in 0..WIDE_FILES {
        let mut file = files.file(RepoPath::new(format!("src/file{index}.rs")).expect("the path is valid"));
        file.hunk(HunkId::from(index as u128)).line(added_line_key(0));
    }

    let mut file = files.file(RepoPath::new("src/long.rs").expect("the path is valid"));
    let mut hunk = file.hunk(HunkId::from(u128::MAX));
    for index in 0..LONG_HUNK_LINES {
        hunk.line(added_line_key(index));
    }

    tree.build()
}

/// Returns the change ID whose 16 bytes hold the number `index`, in jj's reverse-hex form.
fn change_id(index: usize) -> ChangeId {
    const REVERSE_HEX: &[u8; 16] = b"zyxwvutsrqponmlk";

    let id: String = format!("{index:032x}")
        .chars()
        .map(|digit| char::from(REVERSE_HEX[digit.to_digit(16).expect("`x` writes hex digits") as usize]))
        .collect();

    ChangeId::new(id).expect("16 bytes in reverse-hex form are a change ID")
}

/// Returns the key of the added line at `index`, counted from 0.
fn added_line_key(index: u32) -> LineKey {
    LineKey {
        side: Side::New,
        number: LineNumber::from_index(index),
    }
}

fn line_node(tree: &Tree<HunkId>, index: usize) -> Node<'_, HunkId> {
    tree.nodes(Level::Line).nth(index).expect("the tree has the line")
}

#[divan::bench]
fn build_without_tokens(bencher: Bencher<'_, '_>) {
    let keys = Keys::new();
    bencher.bench_local(|| keys.build(0));
}

#[divan::bench]
fn build_with_tokens(bencher: Bencher<'_, '_>) {
    let keys = Keys::new();
    bencher.bench_local(|| keys.build(TOKENS_PER_LINE));
}

/// Builds the tree with the memory of the previous one, as a reload can.
#[divan::bench]
fn rebuild_with_tokens(bencher: Bencher<'_, '_>) {
    let keys = Keys::new();
    bencher
        .with_inputs(|| keys.build(TOKENS_PER_LINE))
        .bench_local_values(|previous| keys.fill(previous.into_builder(), TOKENS_PER_LINE));
}

/// Carries the selection of a line in the middle of the stack into a new tree, as a reload does.
#[divan::bench]
fn carry_into_a_new_tree(bencher: Bencher<'_, '_>) {
    let keys = Keys::new();
    let tree = keys.build(0);
    let selection = Selection::node(line_node(&tree, 100_000));

    bencher
        .with_inputs(|| keys.build(0))
        .bench_local_refs(|new| selection.carry(&tree, new));
}

/// Returns the wide stack and the keys of the selection of the hunk of the last of its 5,000 one-line files.
fn wide_commit_keys() -> (Tree<HunkId>, SelectionKeys<HunkId>) {
    let tree = build_wide();
    let hunk = tree
        .nodes(Level::Hunk)
        .nth(WIDE_FILES - 1)
        .expect("the tree has the hunk");
    let keys = Selection::node(hunk).keys(&tree);

    (tree, keys)
}

/// Returns the wide stack and the keys of the selection of the line at `index` of its hunk of 100,000 lines.
fn long_hunk_keys(index: usize) -> (Tree<HunkId>, SelectionKeys<HunkId>) {
    let tree = build_wide();
    let keys = Selection::node(line_node(&tree, WIDE_FILES + index)).keys(&tree);

    (tree, keys)
}

/// Restores the selection of the hunk of the last of 5,000 one-line files in one commit.
#[divan::bench]
fn restore_in_a_wide_commit(bencher: Bencher<'_, '_>) {
    let (tree, keys) = wide_commit_keys();

    bencher.bench_local(|| Selection::restore(&tree, &keys));
}

/// Restores the same selection after a file appeared before the selected one, so that the file's index is off by one.
#[divan::bench]
fn restore_a_shifted_file_in_a_wide_commit(bencher: Bencher<'_, '_>) {
    let (tree, mut keys) = wide_commit_keys();
    for path in [&mut keys.anchor, &mut keys.head] {
        path[1].index_in_parent = path[1].index_in_parent.map(|index| index - 1);
    }

    bencher.bench_local(|| Selection::restore(&tree, &keys));
}

/// Restores the selection of the last line of a hunk with 100,000 lines.
#[divan::bench]
fn restore_in_a_long_hunk(bencher: Bencher<'_, '_>) {
    let (tree, keys) = long_hunk_keys(LONG_HUNK_LINES as usize - 1);

    bencher.bench_local(|| Selection::restore(&tree, &keys));
}

/// Restores the selection of the middle line of a hunk with 100,000 lines from keys without indices.
#[divan::bench]
fn restore_by_keys_alone_in_a_long_hunk(bencher: Bencher<'_, '_>) {
    let (tree, mut keys) = long_hunk_keys(LONG_HUNK_LINES as usize / 2);
    for step in keys.anchor.iter_mut().chain(&mut keys.head) {
        step.index_in_parent = None;
    }

    bencher.bench_local(|| Selection::restore(&tree, &keys));
}

/// Restores the selection of a line that a hunk with 100,000 lines doesn't have from keys without indices, which
/// reads the key of every line of the hunk twice: once to look for the key, and once to find the line with the nearest
/// number.
#[divan::bench]
fn restore_a_missing_line_by_keys_alone_in_a_long_hunk(bencher: Bencher<'_, '_>) {
    let (tree, mut keys) = long_hunk_keys(LONG_HUNK_LINES as usize / 2);
    for path in [&mut keys.anchor, &mut keys.head] {
        for step in path.iter_mut() {
            step.index_in_parent = None;
        }
        let line = path.last_mut().expect("the path ends at the line");
        line.key = OwnedKey::Line(added_line_key(2 * LONG_HUNK_LINES));
    }

    bencher.bench_local(|| Selection::restore(&tree, &keys));
}

/// Moves from the last line of a hunk around to its first line, and back.
#[divan::bench]
fn next_and_previous_line(bencher: Bencher<'_, '_>) {
    let tree = Keys::new().build(0);
    let last_line_of_hunk = tree
        .nodes(Level::Line)
        .skip(100_000)
        .find(|line| line.index_in_parent() == LINES_PER_HUNK as usize - 1)
        .expect("the tree has hunks after its 100,000th line");
    let mut selection = Selection::node(last_line_of_hunk);

    bencher.bench_local(|| {
        selection.go(Within::Node(tree.root()), &Folds::default(), Movement::Next, false);
        selection.go(Within::Node(tree.root()), &Folds::default(), Movement::Previous, false);
    });
}

/// Finds the next unreviewed hunk after the first line, when only the last hunk is unreviewed, so that the predicate
/// looks up every hunk in a set.
#[divan::bench]
fn find_the_next_unreviewed_hunk(bencher: Bencher<'_, '_>) {
    let tree = Keys::new().build(TOKENS_PER_LINE);
    let mut reviewed: HashSet<HunkId> = tree
        .nodes(Level::Hunk)
        .filter_map(|hunk| match hunk.key() {
            Key::Hunk(key) => Some(*key),
            _ => None,
        })
        .collect();
    reviewed.remove(&HunkId::from(
        u128::from(HUNKS_PER_FILE) * (COMMITS * FILES_PER_COMMIT) as u128,
    ));

    bencher.bench_local(|| {
        line_node(&tree, 0)
            .following(Level::Hunk)
            .find(|hunk| matches!(hunk.key(), Key::Hunk(key) if !reviewed.contains(key)))
            .map(|hunk| hunk.id())
    });
}
