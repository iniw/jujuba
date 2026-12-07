use std::{collections::HashMap, sync::Arc};

use itertools::Itertools;
use model::{ChangeId, HunkId, RepoPath, Side};
use outline::{EntryKey, Key, Level, Tree};
use repo::FileKind;
use rstest::rstest;

use crate::{
    commits::{CommitDetails, CommitModel, DiffKey, DiffState, FileModel, FileStatus},
    content::{PreparedDiff, SizeLimits, Version, tests::content_of},
};

/// Returns a modified file at `path` whose diff from `old` to `new` is ready.
pub(crate) fn file(path: &str, old: &[u8], new: &[u8]) -> FileModel {
    let limits = SizeLimits::default();
    let (old, new) = (content_of(old, limits), content_of(new, limits));
    let version = |content| Version {
        content,
        kind: FileKind::File { executable: false },
    };
    let diff = PreparedDiff::new(Some(version(&old)), Some(version(&new)), limits);

    FileModel {
        path: RepoPath::new(path).expect("the path is valid"),
        status: FileStatus::Modified,
        key: DiffKey {
            before: None,
            after: None,
        },
        diff: DiffState::Ready(diff.shape.clone()),
        full: Some(Arc::new(diff)),
        copy_source: None,
    }
}

fn commit(description: &str, files: Vec<FileModel>) -> CommitModel {
    CommitModel::new(
        ChangeId::new("kxqzvrmnlpwtsoyukxqzvrmnlpwtsoyu").expect("the change ID is valid"),
        description,
        CommitDetails::default(),
        files,
        SizeLimits::default(),
    )
}

fn build(commits: &[CommitModel]) -> Tree<HunkId> {
    let mut tree = Tree::builder();
    for commit in commits {
        commit.add_to(&mut tree);
    }

    tree.build()
}

/// The keys of the lines of each entry of the only commit, by hunk, as text, such as `-2` for the second line of the
/// old side.
fn entries(tree: &Tree<HunkId>) -> Vec<(String, Vec<Vec<String>>)> {
    let line = |node: outline::Node<'_, HunkId>| match node.key() {
        Key::Line(line) if line.side == Side::Old => format!("-{}", line.number),
        Key::Line(line) => format!("{}", line.number),
        key => panic!("{key:?} isn't a line"),
    };

    tree.nodes(Level::Entry)
        .map(|entry| {
            let name = match entry.key() {
                Key::Entry(EntryKey::Description(_)) => "description".to_owned(),
                Key::Entry(EntryKey::File(path)) => path.to_string(),
                key => panic!("{key:?} isn't an entry"),
            };
            let hunks = entry
                .children()
                .map(|hunk| hunk.children().map(line).collect_vec())
                .collect_vec();
            (name, hunks)
        })
        .collect()
}

/// The description has one hunk with its lines, or with one line when it has none, before the hunks of the files whose
/// diff is ready.
#[rstest]
#[case::lines("title\n\nbody\n", &["1", "2", "3"])]
#[case::no_lines("", &["1"])]
fn the_tree_has_the_description_s_hunk_then_the_hunks_of_ready_files(
    #[case] description: &str,
    #[case] description_lines: &[&str],
) {
    let pending = FileModel {
        diff: DiffState::Pending,
        full: None,
        ..file("pending", b"", b"")
    };
    let commit = commit(
        description,
        vec![
            file("text", b"a\nb\n", b"a\nc\n"),
            file("binary", b"\0", b"\0\0"),
            pending,
        ],
    );

    let tree = build(&[commit]);

    let lines = |lines: &[&str]| lines.iter().map(|line| (*line).to_owned()).collect_vec();
    assert_eq!(
        entries(&tree),
        [
            ("description".to_owned(), vec![lines(description_lines)]),
            ("text".to_owned(), vec![lines(&["1", "-2", "2"])]),
            ("binary".to_owned(), vec![lines(&["1"])]),
            ("pending".to_owned(), vec![]),
        ]
    );
}

#[test]
fn description_lines_are_found_by_their_index() {
    let commit = commit("title\r\n\nlast", Vec::new());
    let description = commit.description().expect("a commit has a description");

    assert_eq!(
        (0..4).map(|line| description.line(line)).collect_vec(),
        ["title", "", "last", ""]
    );
}

#[test]
fn a_change_of_the_files_gives_the_model_a_new_revision() {
    let mut model = commit("Add a file", vec![file("a.rs", b"a\n", b"b\n")]);
    let first = model.revision();

    // The full diffs only serve drawing, so the trees that derive from the model stay.
    let (key, full) = (model.files()[0].key.clone(), model.files()[0].full.clone());
    model.drop_full_diffs();
    model.keep_full_diffs(&HashMap::from([(&key, &full.expect("the file has its full diff"))]));
    assert_eq!(model.revision(), first);

    model.files_mut()[0].diff = DiffState::Pending;
    assert_ne!(model.revision(), first);
}
