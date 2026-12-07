use std::{assert_matches, fs};

use itertools::Itertools as _;
use model::RepoPath;
use repo_fixture::TestRepo;
use rstest::rstest;

use crate::{
    Config, Contents, CopyKind, CopySource, FileChange, FileKind, LoadError, Parent, Range, RangeEnd, RangeError,
    Revset, RevsetError, Workspace,
    test_support::{Merges, change_ids, contents, index_of, load, open, revset},
};

#[tokio::test]
async fn the_stack_holds_the_commits_from_trunk_to_the_working_copy_newest_first() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(
        &[&repo.root_commit()],
        "trunk",
        &[("a", Some("1\n")), ("c", Some("c\n"))],
    );
    repo.set_trunk(&trunk);
    let first = repo.commit(&[&trunk], "first", &[("a", Some("2\n")), ("b", Some("b\n"))]);
    let second = repo.commit(&[&first], "second", &[("b", None)]);
    repo.set_bookmark("feature", &first);
    repo.edit(&second);

    let stack = load(repo.root(), Range::default()).await;

    assert_eq!(
        change_ids(&stack),
        [second.change_id().to_string(), first.change_id().to_string()]
    );
    assert_eq!(stack.base()[0].change_id, trunk.change_id());

    let [second_commit, first_commit] = stack.commits() else {
        panic!("the stack has two commits");
    };
    assert_eq!(second_commit.parents, [Parent::Stack(1)]);
    assert_eq!(first_commit.parents, [Parent::Base(0)]);

    assert_eq!(first_commit.metadata.description, "first");
    assert_eq!(first_commit.metadata.commit_id.as_ref(), first.commit_id());
    assert_eq!(first_commit.metadata.bookmarks, ["feature"]);

    assert_eq!(
        contents(stack.workspace(), &first_commit.files).await,
        [
            ("a".to_owned(), Some("1\n".to_owned()), Some("2\n".to_owned())),
            ("b".to_owned(), None, Some("b\n".to_owned())),
        ]
    );
    assert_eq!(
        contents(stack.workspace(), &second_commit.files).await,
        [("b".to_owned(), Some("b\n".to_owned()), None)]
    );
}

#[tokio::test]
async fn the_user_config_defines_trunk() {
    let mut repo = TestRepo::init();
    let base = repo.commit(&[&repo.root_commit()], "base", &[]);
    let top = repo.commit(&[&base], "top", &[]);
    repo.edit(&top);

    let config_dir = tempfile::tempdir().expect("the temporary directory can be created");
    let config_file = config_dir.path().join("config.toml");
    fs::write(
        &config_file,
        "revset-aliases.'trunk()' = 'description(exact:\"base\")'\n",
    )
    .expect("the config can be written");

    let config = Config::from_environment().with_user_config([config_file]);
    let live = Workspace::open(repo.root(), config)
        .await
        .expect("the workspace opens")
        .open_live(Range::default())
        .await
        .expect("the stack loads");

    assert_eq!(live.stack().base()[0].change_id, base.change_id());
    assert_eq!(change_ids(live.stack()), [top.change_id().to_string()]);
}

#[tokio::test]
async fn a_range_with_merges_lists_each_commit_before_its_parents() {
    let merges = Merges::new();

    let stack = load(merges.repo.root(), merges.range()).await;

    let index = |commit| index_of(&stack, commit);
    assert_eq!(stack.commits().len(), 5);
    assert_eq!(
        stack.commits()[index(&merges.top)].parents,
        [Parent::Stack(index(&merges.merge))]
    );
    for merge in [&merges.merge, &merges.unresolved] {
        assert_eq!(
            stack.commits()[index(merge)].parents,
            [Parent::Stack(index(&merges.left)), Parent::Stack(index(&merges.right))]
        );
    }
    for side in [&merges.left, &merges.right] {
        assert_eq!(stack.commits()[index(side)].parents, [Parent::Base(0)]);
    }

    for (index, commit) in stack.commits().iter().enumerate() {
        for parent in &commit.parents {
            if let Parent::Stack(parent) = *parent {
                assert!(parent > index, "{commit:?} comes before its parents");
            }
        }
    }
}

#[tokio::test]
async fn the_branch_of_the_working_copy_comes_first() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    repo.set_trunk(&trunk);
    let working_copy = repo.commit(&[&trunk], "working copy", &[]);
    repo.edit(&working_copy);
    // The other branch is newer, so it would come first in the order of the index.
    let other = repo.commit(&[&trunk], "other", &[]);

    let stack = load(
        repo.root(),
        Range {
            head: Revset::from(format!("@ | {}", other.change_id())),
            ..Range::default()
        },
    )
    .await;

    assert_eq!(
        change_ids(&stack),
        [working_copy.change_id().to_string(), other.change_id().to_string()]
    );
}

#[tokio::test]
async fn a_merge_commit_changes_files_against_the_merge_of_its_parents() {
    let merges = Merges::new();

    let stack = load(merges.repo.root(), merges.range()).await;
    let merge = &stack.commits()[index_of(&stack, &merges.merge)];

    let [a, shared] = &*merge.files else {
        panic!("the merge changes `a` and `shared`: {:?}", merge.files);
    };

    let FileChange::Modified { before, .. } = &a.change else {
        panic!("the merge modifies `a`");
    };
    assert_eq!(
        before.kind(),
        FileKind::Conflict,
        "the parents of the merge conflict in `a`"
    );
    assert_eq!(
        contents(stack.workspace(), std::slice::from_ref(shared)).await,
        [(
            "shared".to_owned(),
            Some("L\n2\n3\n4\nR\n".to_owned()),
            Some("L\n2\n3\n4\nR\nM\n".to_owned())
        )],
        "the merge starts from the changes of both parents",
    );

    let unresolved = &stack.commits()[index_of(&stack, &merges.unresolved)];
    assert!(
        unresolved.files.is_empty(),
        "a merge that keeps the conflict of its parents changes nothing: {:?}",
        unresolved.files
    );
}

#[tokio::test]
async fn the_head_of_a_range_may_be_any_commit() {
    let merges = Merges::new();

    let stack = load(
        merges.repo.root(),
        Range {
            head: revset(&[&merges.left]),
            ..Range::default()
        },
    )
    .await;

    assert_eq!(change_ids(&stack), [merges.left.change_id().to_string()]);
}

#[tokio::test]
async fn a_base_with_several_commits_bounds_the_range() {
    let merges = Merges::new();

    let stack = load(
        merges.repo.root(),
        Range {
            base: revset(&[&merges.left, &merges.right]),
            head: revset(&[&merges.top]),
        },
    )
    .await;

    assert_eq!(
        change_ids(&stack),
        [merges.top.change_id().to_string(), merges.merge.change_id().to_string()]
    );

    let base_index = |commit: &repo_fixture::Commit| {
        stack
            .base()
            .iter()
            .position(|base| base.change_id == commit.change_id())
            .expect("the commit is a base commit")
    };
    assert_eq!(stack.base().len(), 2);
    assert_eq!(
        stack.commits()[1].parents,
        [
            Parent::Base(base_index(&merges.left)),
            Parent::Base(base_index(&merges.right))
        ]
    );
}

#[rstest]
#[case::unknown_bookmark(Range { head: Revset::from("no-such-bookmark"), ..Range::default() }, RangeEnd::Head)]
#[case::syntax_error(Range { base: Revset::from("trunk("), ..Range::default() }, RangeEnd::Base)]
#[tokio::test]
async fn an_invalid_revset_reports_which_end_of_the_range_it_is(#[case] range: Range, #[case] expected: RangeEnd) {
    let repo = TestRepo::init();

    let error = open(repo.root())
        .await
        .open_live(range)
        .await
        .expect_err("the range is invalid");

    assert_matches!(
        error,
        LoadError::Range(RangeError { end, error: RevsetError::Parse(_) | RevsetError::Resolution(_) })
            if end == expected
    );
}

#[tokio::test]
async fn a_prefix_needs_to_be_unique_only_among_the_commits_that_jj_log_shows() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    repo.set_trunk(&trunk);

    // Commits on the trunk until two of them share the first letter of their change IDs.
    let mut commits: Vec<repo_fixture::Commit> = Vec::new();
    let (shown, hidden) = loop {
        let commit = repo.commit(&[&trunk], "commit", &[]);
        let first_letter = |commit: &repo_fixture::Commit| commit.change_id().to_string().chars().next();
        if let Some(twin) = commits
            .iter()
            .find(|other| first_letter(other) == first_letter(&commit))
        {
            break (commit, twin.clone());
        }
        commits.push(commit);
    };
    repo.edit(&shown);

    let config_dir = tempfile::tempdir().expect("the temporary directory can be created");
    let config_file = config_dir.path().join("config.toml");
    fs::write(&config_file, "revsets.short-prefixes = '@'\n").expect("the config can be written");
    let prefix = &shown.change_id().to_string()[..1];
    assert!(hidden.change_id().to_string().starts_with(prefix));

    let live = Workspace::open(repo.root(), Config::from_environment().with_user_config([config_file]))
        .await
        .expect("the workspace opens")
        .open_live(Range {
            head: Revset::from(prefix),
            ..Range::default()
        })
        .await
        .expect("the prefix names the commit that jj log shows");

    assert_eq!(change_ids(live.stack()), [shown.change_id().to_string()]);
}

#[tokio::test]
async fn the_working_copy_version_of_a_path_is_its_version_in_the_working_copy_commit_s_tree() {
    let mut repo = TestRepo::init();
    let old_trunk = repo.commit(&[&repo.root_commit()], "old trunk", &[("f", Some("1\n2\n"))]);
    let new_trunk = repo.commit(&[&old_trunk], "new trunk", &[("f", Some("top\n1\n2\n"))]);
    repo.set_trunk(&new_trunk);
    let feature = repo.commit(&[&old_trunk], "feature", &[("f", Some("1\ntwo\n"))]);
    // The merge with the trunk changes no file against the merge of its parents, so no commit of the stack has the
    // version of the working copy, which has the trunk's line and the feature's.
    let merge = repo.commit(&[&feature, &new_trunk], "merge", &[]);
    repo.edit(&merge);

    let stack = load(repo.root(), Range::default()).await;
    let version = stack
        .working_copy_version(&RepoPath::new("f").expect("the path is valid"))
        .await
        .expect("the tree reads")
        .expect("the working copy has the file");
    let contents = stack
        .workspace()
        .read(&RepoPath::new("f").expect("the path is valid"), &version, u64::MAX)
        .await
        .expect("the version reads");

    assert_matches!(contents, Contents::Bytes(bytes) if bytes == b"top\n1\ntwo\n");
    assert_eq!(
        stack
            .working_copy_version(&RepoPath::new("absent").expect("the path is valid"))
            .await
            .expect("the tree reads"),
        None
    );
}

#[tokio::test]
async fn each_change_id_has_the_shortest_prefix_that_tells_it_apart() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    repo.set_trunk(&trunk);
    let first = repo.commit(&[&trunk], "first", &[("a", Some("1\n"))]);
    let second = repo.commit(&[&first], "second", &[("b", Some("1\n"))]);
    repo.edit(&second);

    let stack = load(repo.root(), Range::default()).await;
    let prefixes = stack
        .commits()
        .iter()
        .map(|commit| &commit.metadata.change_id.as_ref()[..commit.metadata.change_id_prefix_len])
        .collect_vec();

    assert!(
        prefixes.iter().all(|prefix| !prefix.is_empty() && prefix.len() < 12),
        "{prefixes:?}"
    );
    assert!(
        !prefixes[0].starts_with(prefixes[1]) && !prefixes[1].starts_with(prefixes[0]),
        "{prefixes:?}"
    );
}

/// The lines of a file that is long enough for jj to tell its copies, each with `marker`.
fn lines(marker: &str) -> String {
    (1..=10).map(|line| format!("line {line} of {marker}\n")).collect()
}

/// The files that `commit` changes in the default range of the repository at `repo`: the path of each, where it comes
/// from, and whether its versions differ.
async fn copied_files(repo: &TestRepo, commit: &repo_fixture::Commit) -> Vec<(String, Option<CopySource>, bool)> {
    let stack = load(repo.root(), Range::default()).await;
    stack.commits()[index_of(&stack, commit)]
        .files
        .iter()
        .map(|file| {
            let changes = file.change.before() != file.change.after();
            (file.path.to_string(), file.source.clone(), changes)
        })
        .collect()
}

#[rstest]
#[case::unchanged(lines("a"), false)]
#[case::changed(lines("a").replace("line 5 of a", "line 5, changed"), true)]
#[tokio::test]
async fn a_renamed_file_comes_from_its_old_path(#[case] renamed: String, #[case] changes: bool) {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("old", Some(&lines("a")))]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(&[&trunk], "rename", &[("old", None), ("new", Some(&renamed))]);
    repo.edit(&commit);

    assert_eq!(
        copied_files(&repo, &commit).await,
        [(
            "new".to_owned(),
            Some(CopySource {
                path: RepoPath::new("old").expect("the path is valid"),
                kind: CopyKind::Rename
            }),
            changes
        )]
    );
}

#[tokio::test]
async fn a_copied_file_comes_from_the_file_that_it_copies() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("a", Some(&lines("a")))]);
    repo.set_trunk(&trunk);
    // jj tells a copy from a file that the same commit changes.
    let commit = repo.commit(
        &[&trunk],
        "copy",
        &[
            ("a", Some(&format!("{}more\n", lines("a")))),
            ("copy", Some(&lines("a"))),
        ],
    );
    repo.edit(&commit);

    assert_eq!(
        copied_files(&repo, &commit).await,
        [
            ("a".to_owned(), None, true),
            (
                "copy".to_owned(),
                Some(CopySource {
                    path: RepoPath::new("a").expect("the path is valid"),
                    kind: CopyKind::Copy
                }),
                false
            ),
        ]
    );
}

#[tokio::test]
async fn the_default_range_has_the_whole_branch_of_an_older_working_copy_commit() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    repo.set_trunk(&trunk);
    let first = repo.commit(&[&trunk], "first", &[]);
    let second = repo.commit(&[&first], "second", &[]);
    // As after `jj edit` of the older commit.
    repo.edit(&first);

    let stack = load(repo.root(), Range::default()).await;

    assert_eq!(
        change_ids(&stack),
        [second.change_id().to_string(), first.change_id().to_string()]
    );
}
