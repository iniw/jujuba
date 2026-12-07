use std::{assert_matches, fs, path::Path, time::SystemTime};

use futures::FutureExt as _;
use itertools::Itertools as _;
use model::RepoPath;
use repo_fixture::TestRepo;
use rstest::rstest;

use crate::{
    ChangedPaths, CopyKind, CopySource, FileKind, FileVersion, LiveStack, Notification, Range, Revset, Stack,
    WorkingCopyFiles,
    test_support::{
        Merges, contents, everything_changed, index_of, open_live, paths, paths_changed, repository_changed,
    },
};

/// A repository whose working-copy commit is on `trunk()` and changes `a` from `1\n` to `2\n`.
fn repo() -> TestRepo {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(
        &[&repo.root_commit()],
        "trunk",
        &[("a", Some("1\n")), ("b", Some("b\n"))],
    );
    repo.set_trunk(&trunk);
    let commit = repo.commit(&[&trunk], "commit", &[("a", Some("2\n"))]);
    repo.edit(&commit);

    repo
}

/// Loads a live stack of `range` in the workspace at `path`, and takes its first snapshot.
async fn started(path: &Path, range: Range) -> LiveStack {
    let mut live = open_live(path, range).await;
    live.apply(everything_changed())
        .await
        .expect("the first snapshot succeeds");

    live
}

/// Applies `notification` to `live`, and returns the new stack.
async fn apply(live: &mut LiveStack, notification: Notification) -> Stack {
    live.apply(notification)
        .await
        .expect("the notification applies")
        .expect("the stack changed")
}

/// Returns where the files of the working-copy commit of `stack` come from, and checks that it is the commit at
/// `index`.
fn files_of_working_copy(stack: &Stack, index: usize) -> &WorkingCopyFiles {
    let working_copy = stack.working_copy().expect("the working-copy commit is in the stack");
    assert_eq!(working_copy.index, index);
    &working_copy.files
}

/// Returns the files that the commit at `index` changes, with their contents after the change.
async fn files_at(stack: &Stack, index: usize) -> Vec<(String, Option<String>)> {
    contents(stack.workspace(), &stack.commits()[index].files)
        .await
        .into_iter()
        .map(|(path, _before, after)| (path, after))
        .collect()
}

/// What jj keeps on disk about the repository's operations and the working copy, which jujuba must not change.
#[derive(Debug, PartialEq, Eq)]
struct JjState {
    op_heads: Vec<String>,
    working_copy: Vec<(String, Vec<u8>, SystemTime)>,
}

impl JjState {
    fn read(root: &Path) -> Self {
        let entries = |dir: &Path| {
            let mut entries = fs::read_dir(dir)
                .expect("the directory can be read")
                .map(|entry| entry.expect("the entry can be read").path())
                .collect_vec();
            entries.sort_unstable();
            entries
        };

        let file_name = |path: &Path| {
            path.file_name()
                .expect("an entry has a name")
                .to_string_lossy()
                .into_owned()
        };

        Self {
            op_heads: entries(&root.join(".jj/repo/op_heads/heads"))
                .iter()
                .map(|path| file_name(path))
                .collect(),
            working_copy: entries(&root.join(".jj/working_copy"))
                .iter()
                .filter(|path| path.is_file())
                .map(|path| {
                    let content = fs::read(path).expect("the file can be read");
                    let modified = path.metadata().and_then(|metadata| metadata.modified());
                    (
                        file_name(path),
                        content,
                        modified.expect("the file has a modification time"),
                    )
                })
                .collect(),
        }
    }
}

#[tokio::test]
async fn the_first_snapshot_completes_the_stack_that_opening_returns() {
    let repo = repo();
    repo.write("c", "c\n");

    let mut live = open_live(repo.root(), Range::default()).await;
    assert_matches!(files_of_working_copy(live.stack(), 0), WorkingCopyFiles::Pending);
    assert_eq!(
        files_at(live.stack(), 0).await,
        [("a".to_owned(), Some("2\n".to_owned()))]
    );

    let stack = apply(&mut live, everything_changed()).await;

    assert_matches!(files_of_working_copy(&stack, 0), WorkingCopyFiles::Snapshot { .. });
    assert_eq!(
        files_at(&stack, 0).await,
        [
            ("a".to_owned(), Some("2\n".to_owned())),
            ("c".to_owned(), Some("c\n".to_owned()))
        ]
    );
}

#[rstest]
#[case::changed_paths(ChangedPaths::Paths([RepoPath::new("a").expect("the path is valid")].into()))]
#[case::unknown_changes(ChangedPaths::Unknown)]
#[tokio::test]
async fn a_snapshot_sees_a_file_written_in_the_working_copy_without_changing_jj_state(#[case] changed: ChangedPaths) {
    let repo = repo();
    let mut live = started(repo.root(), Range::default()).await;
    let jj_state = JjState::read(repo.root());

    repo.write("a", "3\n");
    let stack = apply(
        &mut live,
        Notification {
            repository_changed: false,
            paths: changed,
        },
    )
    .await;

    assert_eq!(files_at(&stack, 0).await, [("a".to_owned(), Some("3\n".to_owned()))]);
    assert_eq!(JjState::read(repo.root()), jj_state);
}

#[tokio::test]
async fn a_snapshot_of_changed_paths_examines_only_those_paths() {
    let repo = repo();
    let mut live = started(repo.root(), Range::default()).await;

    repo.write("a", "3\n");
    repo.write("b", "changed\n");
    let stack = apply(&mut live, paths_changed(&["a"])).await;

    assert_eq!(files_at(&stack, 0).await, [("a".to_owned(), Some("3\n".to_owned()))]);
}

#[tokio::test]
async fn a_snapshot_keeps_the_changes_that_earlier_snapshots_saw() {
    let repo = repo();
    let mut live = started(repo.root(), Range::default()).await;

    repo.write("b", "changed\n");
    apply(&mut live, paths_changed(&["b"])).await;
    repo.write("c", "c\n");
    let stack = apply(&mut live, paths_changed(&["c"])).await;

    assert_eq!(
        files_at(&stack, 0).await,
        [
            ("a".to_owned(), Some("2\n".to_owned())),
            ("b".to_owned(), Some("changed\n".to_owned())),
            ("c".to_owned(), Some("c\n".to_owned())),
        ]
    );
}

#[tokio::test]
async fn a_snapshot_of_a_changed_directory_sees_the_files_in_it() {
    let repo = repo();
    repo.write("old/x", "x\n");
    let mut live = started(repo.root(), Range::default()).await;

    // Moving a directory reports only the directory, not the files in it.
    fs::rename(repo.root().join("old"), repo.root().join("new")).expect("the directory can be moved");
    let stack = apply(&mut live, paths_changed(&["old", "new"])).await;

    assert_eq!(
        files_at(&stack, 0).await,
        [
            ("a".to_owned(), Some("2\n".to_owned())),
            ("new/x".to_owned(), Some("x\n".to_owned()))
        ]
    );
}

#[tokio::test]
async fn a_snapshot_without_changes_returns_nothing() {
    let repo = repo();
    let mut live = started(repo.root(), Range::default()).await;

    repo.write("a", "2\n");
    let stack = live
        .apply(paths_changed(&["a"]))
        .await
        .expect("the notification applies");

    assert!(stack.is_none(), "the files are the same");
}

#[tokio::test]
async fn a_write_of_an_ignored_file_returns_nothing() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[(".gitignore", Some("target/\n"))]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(&[&trunk], "commit", &[("a", Some("a\n"))]);
    repo.edit(&commit);
    let mut live = started(repo.root(), Range::default()).await;

    repo.write("target/debug/x", "x\n");
    let stack = live
        .apply(paths_changed(&["target", "target/debug", "target/debug/x"]))
        .await
        .expect("the notification applies");

    assert!(stack.is_none(), "the ignored file changes nothing");
}

#[tokio::test]
async fn a_change_of_jj_state_of_the_working_copy_loads_the_stack_again() {
    let mut repo = repo();
    let mut live = started(repo.root(), Range::default()).await;

    // jj rewrites the working-copy commit and writes its new state, but the watcher has only reported a changed file
    // so far.
    let working_copy = repo.working_copy();
    repo.rewrite(&working_copy, &[("a", Some("3\n"))]);
    repo.write("b", "changed\n");
    let stack = apply(&mut live, paths_changed(&["b"])).await;

    assert_matches!(files_of_working_copy(&stack, 0), WorkingCopyFiles::Snapshot { .. });
    assert_eq!(
        files_at(&stack, 0).await,
        [
            ("a".to_owned(), Some("3\n".to_owned())),
            ("b".to_owned(), Some("changed\n".to_owned()))
        ]
    );
}

#[tokio::test]
async fn a_stale_workspace_shows_the_recorded_files_until_jj_updates_it() {
    let mut repo = repo();
    let trunk = repo.working_copy();
    let root = repo.add_workspace("second", &trunk);
    let second = repo.working_copy_of("second");
    // Another workspace rewrites the second workspace's working-copy commit, so the second workspace is stale.
    repo.rewrite(&second, &[("s", Some("s\n"))]);

    let mut live = started(&root, Range::default()).await;
    assert_matches!(files_of_working_copy(live.stack(), 0), WorkingCopyFiles::Stale);

    fs::write(root.join("w"), "w\n").expect("the file can be written");
    let stack = live
        .apply(paths_changed(&["w"]))
        .await
        .expect("the notification applies");
    assert!(stack.is_none(), "a write in a stale workspace changes nothing");

    // `jj workspace update-stale` updates the working copy without a new operation.
    repo.update_stale_workspace("second");
    let stack = apply(&mut live, repository_changed(&["s"])).await;

    assert_matches!(files_of_working_copy(&stack, 0), WorkingCopyFiles::Snapshot { .. });
    assert_eq!(
        files_at(&stack, 0).await,
        [
            ("s".to_owned(), Some("s\n".to_owned())),
            ("w".to_owned(), Some("w\n".to_owned()))
        ]
    );
}

#[tokio::test]
async fn a_snapshot_between_jj_operation_and_its_update_of_the_working_copy_is_stale_until_the_update() {
    let mut repo = repo();
    let mut live = started(repo.root(), Range::default()).await;

    // jj writes the operation that rewrites the working-copy commit before it updates the working copy.
    repo.pause_checkouts();
    let working_copy = repo.working_copy();
    repo.rewrite(&working_copy, &[("c", Some("c\n"))]);
    let stack = apply(&mut live, repository_changed(&[])).await;
    assert_matches!(files_of_working_copy(&stack, 0), WorkingCopyFiles::Stale);

    repo.resume_checkouts();
    let stack = apply(&mut live, repository_changed(&["c"])).await;

    assert_matches!(files_of_working_copy(&stack, 0), WorkingCopyFiles::Snapshot { .. });
    assert_eq!(
        files_at(&stack, 0).await,
        [
            ("a".to_owned(), Some("2\n".to_owned())),
            ("c".to_owned(), Some("c\n".to_owned()))
        ]
    );
}

#[tokio::test]
async fn a_snapshot_examines_the_paths_at_which_jj_state_changed() {
    let mut repo = repo();
    let mut live = started(repo.root(), Range::default()).await;

    // jj records `a` while it holds `3`, and the file is back as before when the watcher reports jj's new state. The
    // watcher reported the writes of `a` before, so the notification doesn't list it.
    repo.write("a", "3\n");
    repo.snapshot_working_copy();
    repo.write("a", "2\n");
    let stack = apply(&mut live, repository_changed(&[])).await;

    assert_eq!(files_at(&stack, 0).await, [("a".to_owned(), Some("2\n".to_owned()))]);
}

#[tokio::test]
async fn a_new_write_of_the_same_jj_state_returns_nothing() {
    let repo = repo();
    let mut live = started(repo.root(), Range::default()).await;

    let tree_state = repo.root().join(".jj/working_copy/tree_state");
    let content = fs::read(&tree_state).expect("the state can be read");
    fs::write(&tree_state, content).expect("the state can be written");
    let stack = live
        .apply(repository_changed(&[]))
        .await
        .expect("the notification applies");

    assert!(stack.is_none(), "the stack shows the same");
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlink_to_a_directory_is_a_file_for_the_gitignore_patterns() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[(".gitignore", Some("target/\n"))]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(&[&trunk], "commit", &[]);
    repo.edit(&commit);
    let mut live = started(repo.root(), Range::default()).await;

    // The pattern `target/` only ignores directories, and jj snapshots a symlink as a file.
    let directory = repo.root().parent().expect("the workspace has a parent directory");
    std::os::unix::fs::symlink(directory, repo.root().join("target")).expect("the symlink can be created");
    let stack = apply(&mut live, paths_changed(&["target"])).await;

    assert_eq!(paths(&stack.commits()[0].files), ["target"]);
}

#[tokio::test]
async fn the_descendants_of_the_working_copy_commit_start_from_the_snapshot() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("s", Some("1\n2\n3\n4\n5\n"))]);
    repo.set_trunk(&trunk);
    let working_copy = repo.commit(&[&trunk], "working copy", &[]);
    let child = repo.commit(&[&working_copy], "child", &[("s", Some("C\n2\n3\n4\n5\n"))]);
    repo.edit(&working_copy);
    let range = Range {
        head: Revset::from(child.change_id().to_string()),
        ..Range::default()
    };
    let mut live = started(repo.root(), range).await;

    repo.write("s", "1\n2\n3\n4\nW\n");
    let stack = apply(&mut live, paths_changed(&["s"])).await;

    let child = &stack.commits()[index_of(&stack, &child)];
    assert_eq!(
        contents(stack.workspace(), &child.files).await,
        [(
            "s".to_owned(),
            Some("1\n2\n3\n4\nW\n".to_owned()),
            Some("C\n2\n3\n4\nW\n".to_owned())
        )],
        "the child is rebased onto the snapshot"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_snapshot_that_keeps_failing_shows_the_recorded_files() {
    use std::os::unix::fs::PermissionsExt as _;

    let repo = repo();
    let mut live = started(repo.root(), Range::default()).await;

    repo.write("unreadable", "u\n");
    let path = repo.root().join("unreadable");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).expect("the permissions can be set");
    let stack = live.apply(paths_changed(&["unreadable"])).await;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("the permissions can be set");

    let stack = stack
        .expect("a failed snapshot doesn't fail the notification")
        .expect("the stack changed");
    assert_matches!(files_of_working_copy(&stack, 0), WorkingCopyFiles::Failed { .. });
    assert_eq!(files_at(&stack, 0).await, [("a".to_owned(), Some("2\n".to_owned()))]);

    let stack = apply(&mut live, paths_changed(&[])).await;
    assert_matches!(files_of_working_copy(&stack, 0), WorkingCopyFiles::Snapshot { .. });
    assert_eq!(
        files_at(&stack, 0).await,
        [
            ("a".to_owned(), Some("2\n".to_owned())),
            ("unreadable".to_owned(), Some("u\n".to_owned()))
        ],
        "the next snapshot examines the paths of the failed one"
    );
}

/// A step of [`an_incremental_snapshot_equals_a_full_one`]: a change to the working copy or to the repository.
enum Step {
    Write(&'static str, &'static str),
    Remove(&'static str),
    Rename(&'static str, &'static str),

    /// jj snapshots the working copy, as `jj status` does.
    Snapshot,

    /// jj rewrites the trunk and rebases the working-copy commit onto it.
    RewriteTrunk,
}

#[tokio::test]
async fn an_incremental_snapshot_equals_a_full_one() {
    use Step::{Remove, Rename, RewriteTrunk, Snapshot, Write};

    let steps = [
        Write("a", "3\n"),
        Write("dir/x", "x\n"),
        Write("dir/y", "y\n"),
        Remove("b"),
        Snapshot,
        Write("a", "2\n"),
        Rename("dir", "moved"),
        Write(".gitignore", "ignored\n"),
        Write("ignored", "i\n"),
        Write("moved/x", "x2\n"),
        RewriteTrunk,
        Write("b", "b\n"),
        Remove("moved/y"),
        Snapshot,
        Write("deep/er/z", "z\n"),
        Write(".gitignore", ""),
        Remove("a"),
        Write("a", "a\n"),
        RewriteTrunk,
        Rename("deep", "deeper"),
        Snapshot,
        Write("c", "c\n"),
        Remove("c"),
    ];

    let mut repo = TestRepo::init();
    let mut trunk = repo.commit(
        &[&repo.root_commit()],
        "trunk",
        &[("a", Some("1\n")), ("b", Some("b\n"))],
    );
    repo.set_trunk(&trunk);
    let commit = repo.commit(&[&trunk], "commit", &[("a", Some("2\n"))]);
    repo.edit(&commit);
    let mut live = started(repo.root(), Range::default()).await;

    for (index, step) in steps.iter().enumerate() {
        let notification = match *step {
            Write(path, content) => {
                repo.write(path, content);
                paths_changed(&[path])
            }
            Remove(path) => {
                let full = repo.root().join(path);
                if full.is_dir() {
                    fs::remove_dir_all(&full).expect("the directory can be removed");
                } else {
                    fs::remove_file(&full).expect("the file can be removed");
                }
                paths_changed(&[path])
            }
            Rename(from, to) => {
                fs::rename(repo.root().join(from), repo.root().join(to)).expect("the path can be renamed");
                paths_changed(&[from, to])
            }
            Snapshot => {
                repo.snapshot_working_copy();
                repository_changed(&[])
            }
            RewriteTrunk => {
                trunk = repo.rewrite(&trunk, &[("trunk", Some(&format!("{index}\n")))]);
                // The working-copy commit is rebased onto the new trunk, and its new file is written.
                repository_changed(&["trunk"])
            }
        };

        live.apply(notification).await.expect("the notification applies");
        let full = started(repo.root(), Range::default()).await;
        assert_eq!(
            files_at(live.stack(), 0).await,
            files_at(full.stack(), 0).await,
            "step {index}"
        );
    }
}

#[tokio::test]
async fn a_file_that_a_gitignore_ignores_after_it_was_written_shows_as_jj_records_it() {
    let mut repo = repo();
    let mut live = started(repo.root(), Range::default()).await;

    repo.write("scratch.log", "x\n");
    let stack = apply(&mut live, paths_changed(&["scratch.log"])).await;
    assert_eq!(paths(&stack.commits()[0].files), ["a", "scratch.log"]);

    repo.write(".gitignore", "*.log\n");
    live.apply(paths_changed(&[".gitignore"]))
        .await
        .expect("the notification applies");
    let live_paths = paths(&live.stack().commits()[0].files);

    repo.snapshot_working_copy();
    let recorded = open_live(repo.root(), Range::default()).await;
    assert_eq!(
        live_paths,
        paths(&recorded.stack().commits()[0].files),
        "the live stack shows what jj records"
    );
}

#[tokio::test]
async fn a_new_file_that_grows_past_the_size_limit_is_untracked() {
    let repo = repo();
    let mut live = started(repo.root(), Range::default()).await;

    repo.write("download", "start\n");
    let stack = apply(&mut live, paths_changed(&["download"])).await;
    assert_eq!(paths(&stack.commits()[0].files), ["a", "download"]);

    // The default `snapshot.max-new-file-size` is 1 MiB.
    repo.write("download", &"x".repeat(3 << 20));
    live.apply(paths_changed(&["download"]))
        .await
        .expect("the notification applies");

    let full = started(repo.root(), Range::default()).await;
    assert_eq!(
        paths(&live.stack().commits()[0].files),
        paths(&full.stack().commits()[0].files),
        "the live stack equals a full snapshot"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlinked_gitignore_ignores_nothing() {
    let repo = repo();
    repo.write("ignore-patterns", "*.log\n");
    std::os::unix::fs::symlink("ignore-patterns", repo.root().join(".gitignore")).expect("the symlink can be created");
    let mut live = started(repo.root(), Range::default()).await;

    // jj's snapshot doesn't read a `.gitignore` that is a symlink, so it tracks the file.
    repo.write("x.log", "x\n");
    live.apply(paths_changed(&["x.log"]))
        .await
        .expect("the notification applies");

    let full = started(repo.root(), Range::default()).await;
    assert_eq!(
        paths(&live.stack().commits()[0].files),
        paths(&full.stack().commits()[0].files),
        "the live stack equals a full snapshot"
    );
}

#[tokio::test]
async fn a_descendant_shows_its_change_again_after_the_working_copy_matched_it() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("s", Some("1\n"))]);
    repo.set_trunk(&trunk);
    let working_copy = repo.commit(&[&trunk], "working copy", &[]);
    let child = repo.commit(&[&working_copy], "child", &[("s", Some("2\n"))]);
    repo.edit(&working_copy);
    let range = Range {
        head: Revset::from(child.change_id().to_string()),
        ..Range::default()
    };
    let mut live = started(repo.root(), range.clone()).await;

    // First the working copy holds the child's version of `s`, so the child changes nothing. Then it holds other
    // content, so the child changes `s` again.
    repo.write("s", "2\n");
    let stack = apply(&mut live, paths_changed(&["s"])).await;
    let at = index_of(&stack, &child);
    assert_eq!(
        paths(&stack.commits()[at].files),
        [] as [&str; 0],
        "the child changes nothing"
    );

    repo.write("s", "3\n");
    let stack = apply(&mut live, paths_changed(&["s"])).await;

    let full = started(repo.root(), range).await;
    assert_eq!(
        paths(&stack.commits()[at].files),
        paths(&full.stack().commits()[at].files),
        "the child's files equal those of a full snapshot"
    );
}

#[tokio::test]
async fn a_notification_whose_future_was_dropped_counts_as_a_change_of_every_path() {
    let repo = repo();
    let mut live = started(repo.root(), Range::default()).await;

    repo.write("c", "c\n");
    assert!(
        live.apply(paths_changed(&["c"])).now_or_never().is_none(),
        "the notification is still being applied"
    );
    let stack = apply(&mut live, paths_changed(&[])).await;

    assert_eq!(
        files_at(&stack, 0).await,
        [
            ("a".to_owned(), Some("2\n".to_owned())),
            ("c".to_owned(), Some("c\n".to_owned()))
        ]
    );
}

#[tokio::test]
async fn an_operation_before_the_first_snapshot_is_noticed_without_a_notification_of_the_repository() {
    let mut repo = repo();
    let mut live = open_live(repo.root(), Range::default()).await;

    // An operation that the watcher reported before the live stack loaded rewrites the working-copy commit.
    let working_copy = repo.working_copy();
    repo.rewrite(&working_copy, &[("c", Some("c\n"))]);
    let stack = apply(&mut live, paths_changed(&[])).await;
    assert_matches!(files_of_working_copy(&stack, 0), WorkingCopyFiles::Stale);

    let stack = apply(&mut live, paths_changed(&[])).await;

    assert_matches!(files_of_working_copy(&stack, 0), WorkingCopyFiles::Snapshot { .. });
    assert_eq!(
        files_at(&stack, 0).await,
        [
            ("a".to_owned(), Some("2\n".to_owned())),
            ("c".to_owned(), Some("c\n".to_owned()))
        ]
    );
}

#[tokio::test]
async fn an_operation_whose_notification_was_dropped_loads_with_the_next_notification() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(&[&trunk], "commit", &[]);
    repo.edit(&commit);
    let mut live = started(repo.root(), Range::default()).await;

    // An operation that leaves jj's state of the working copy as it is.
    repo.set_bookmark("feature", &commit);
    assert!(
        live.apply(repository_changed(&[])).now_or_never().is_none(),
        "the notification is still being applied"
    );
    repo.write("c", "c\n");
    let stack = apply(&mut live, paths_changed(&["c"])).await;

    assert_eq!(stack.commits()[0].metadata.bookmarks, ["feature"]);
}

#[tokio::test]
async fn another_range_shows_jj_record_until_the_next_notification_takes_a_snapshot() {
    let repo = repo();
    let mut live = open_live(repo.root(), Range::default()).await;
    repo.write("c", "c\n");

    let stack = live
        .set_range(Range {
            base: Revset::from("root()"),
            ..Range::default()
        })
        .await
        .expect("the range loads");
    assert_eq!(stack.commits().len(), 2, "the range holds the trunk too");
    assert_matches!(files_of_working_copy(&stack, 0), WorkingCopyFiles::Pending);
    assert_eq!(files_at(&stack, 0).await, [("a".to_owned(), Some("2\n".to_owned()))]);

    let stack = apply(&mut live, paths_changed(&[])).await;

    assert_matches!(files_of_working_copy(&stack, 0), WorkingCopyFiles::Snapshot { .. });
    assert_eq!(
        files_at(&stack, 0).await,
        [
            ("a".to_owned(), Some("2\n".to_owned())),
            ("c".to_owned(), Some("c\n".to_owned()))
        ]
    );
}

#[tokio::test]
async fn a_grandchild_below_a_conflict_shows_the_files_of_a_full_snapshot() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(
        &[&repo.root_commit()],
        "trunk",
        &[("x", Some("base\n")), ("z", Some("z\n"))],
    );
    repo.set_trunk(&trunk);
    let working_copy = repo.commit(&[&trunk], "working copy", &[]);
    let child = repo.commit(
        &[&working_copy],
        "child",
        &[("x", Some("child\n")), ("z", Some("z1\n"))],
    );
    let grandchild = repo.commit(&[&child], "grandchild", &[("y", Some("y\n"))]);
    repo.edit(&working_copy);
    let range = Range {
        head: Revset::from(grandchild.change_id().to_string()),
        ..Range::default()
    };
    let mut live = started(repo.root(), range.clone()).await;

    // The working copy's change of `x` conflicts with the child's, which the grandchild doesn't change.
    repo.write("v", "v\n");
    apply(&mut live, paths_changed(&["v"])).await;
    repo.write("x", "working copy\n");
    let stack = apply(&mut live, paths_changed(&["x"])).await;

    let full = started(repo.root(), range).await;
    let at = index_of(&stack, &grandchild);
    assert_eq!(
        paths(&stack.commits()[at].files),
        paths(&full.stack().commits()[at].files)
    );
}

#[tokio::test]
async fn a_conflicted_grandchild_below_a_new_conflict_shows_the_files_of_a_full_snapshot() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(
        &[&repo.root_commit()],
        "trunk",
        &[("x", Some("base\n")), ("p", Some("p\n"))],
    );
    repo.set_trunk(&trunk);
    let working_copy = repo.commit(&[&trunk], "working copy", &[]);
    let child = repo.commit(&[&working_copy], "child", &[("x", Some("child\n"))]);
    let grandchild = repo.commit(
        &[&child],
        "grandchild",
        &[("p", Some("grandchild\n")), ("y", Some("y\n"))],
    );
    repo.edit(&working_copy);
    let range = Range {
        head: Revset::from(grandchild.change_id().to_string()),
        ..Range::default()
    };
    let mut live = started(repo.root(), range.clone()).await;

    // The working copy's change of `p` conflicts with the grandchild's, and then its change of `x` with the child's,
    // which the grandchild doesn't change.
    repo.write("p", "working copy\n");
    apply(&mut live, paths_changed(&["p"])).await;
    repo.write("x", "working copy\n");
    let stack = apply(&mut live, paths_changed(&["x"])).await;

    let full = started(repo.root(), range).await;
    for commit in [&working_copy, &child, &grandchild] {
        let ids = |stack: &Stack| -> Vec<_> {
            stack.commits()[index_of(stack, commit)]
                .files
                .iter()
                .map(|file| {
                    let id = |version: Option<&FileVersion>| version.map(FileVersion::content_id);
                    (file.path.to_string(), id(file.change.before()), id(file.change.after()))
                })
                .collect()
        };
        assert_eq!(ids(&stack), ids(full.stack()), "{:?}", commit.change_id());
    }
}

#[tokio::test]
async fn a_conflict_of_a_rebased_descendant_has_the_labels_that_jj_gives_it() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("x", Some("base\n"))]);
    repo.set_trunk(&trunk);
    let working_copy = repo.commit(&[&trunk], "working copy", &[]);
    let child = repo.commit(&[&working_copy], "child", &[("x", Some("child\n"))]);
    repo.edit(&working_copy);
    let range = Range {
        head: Revset::from(child.change_id().to_string()),
        ..Range::default()
    };
    let mut live = started(repo.root(), range).await;

    repo.write("x", "working copy\n");
    let stack = apply(&mut live, paths_changed(&["x"])).await;

    let child = &stack.commits()[index_of(&stack, &child)];
    let files = contents(stack.workspace(), &child.files).await;
    let [(_, _, Some(conflict))] = files.as_slice() else {
        panic!("the child changes `x`: {files:?}");
    };
    assert!(conflict.contains(" (parents of rebased revision)"), "{conflict}");
    assert!(conflict.contains(" (rebased revision)"), "{conflict}");
}

#[tokio::test]
async fn a_file_written_on_top_of_a_conflict_is_a_file() {
    let mut merges = Merges::new();
    let working_copy = merges.repo.commit(&[&merges.unresolved], "working copy", &[]);
    merges.repo.edit(&working_copy);
    let range = Range {
        head: Revset::from("@"),
        ..Range::default()
    };
    let mut live = started(merges.repo.root(), range).await;

    merges.repo.write("n", "n\n");
    let stack = apply(&mut live, paths_changed(&["n"])).await;

    let files = &stack.commits()[index_of(&stack, &working_copy)].files;
    let kinds = files
        .iter()
        .map(|file| (file.path.to_string(), file.change.after().map(FileVersion::kind)))
        .collect_vec();
    assert_eq!(kinds, [("n".to_owned(), Some(FileKind::File { executable: false }))]);
}

#[rstest]
#[case::changed_paths(paths_changed(&["old", "new"]))]
#[case::unknown_changes(everything_changed())]
#[tokio::test]
async fn a_snapshot_finds_a_file_that_the_agent_renamed(#[case] notification: Notification) {
    let lines: String = (1..=10).map(|line| format!("line {line}\n")).collect();
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("old", Some(&lines))]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(&[&trunk], "commit", &[]);
    repo.edit(&commit);
    let mut live = started(repo.root(), Range::default()).await;

    fs::rename(repo.root().join("old"), repo.root().join("new")).expect("the file can be renamed");
    let stack = apply(&mut live, notification).await;

    // The stack doesn't wait for the tracking of the copies, so the file shows without its source at first.
    let sources = |stack: &Stack| {
        stack.commits()[0]
            .files
            .iter()
            .map(|file| (file.path.to_string(), file.source.clone()))
            .collect_vec()
    };
    assert_eq!(sources(&stack), [("new".to_owned(), None), ("old".to_owned(), None)]);

    let tracking = live
        .take_copy_tracking()
        .expect("the snapshot waits for the tracking of its copies");
    let copies = tracking.run().await.expect("the tracking succeeds");
    let stack = live
        .apply_copies(copies)
        .await
        .expect("the copies apply")
        .expect("the copies change the files");
    let renamed = CopySource {
        path: RepoPath::new("old").expect("the path is valid"),
        kind: CopyKind::Rename,
    };
    assert_eq!(sources(&stack), [("new".to_owned(), Some(renamed))]);
}

#[tokio::test]
async fn a_later_snapshot_shows_the_copies_that_the_last_tracking_found() {
    let lines: String = (1..=10).map(|line| format!("line {line}\n")).collect();
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("old", Some(&lines))]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(&[&trunk], "commit", &[]);
    repo.edit(&commit);
    let mut live = started(repo.root(), Range::default()).await;
    fs::rename(repo.root().join("old"), repo.root().join("new")).expect("the file can be renamed");
    apply(&mut live, paths_changed(&["old", "new"])).await;
    let copies = live
        .take_copy_tracking()
        .expect("the snapshot waits for the tracking of its copies");
    live.apply_copies(copies.run().await.expect("the tracking succeeds"))
        .await
        .expect("the copies apply");

    repo.write("other", "other\n");
    let stack = apply(&mut live, paths_changed(&["other"])).await;

    let source = stack.commits()[0]
        .files
        .iter()
        .find(|file| file.path.as_ref() == "new")
        .and_then(|file| file.source.clone());
    assert_eq!(source.map(|source| source.kind), Some(CopyKind::Rename));
}
