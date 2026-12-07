//! What the tests of several modules share.

use std::path::Path;

use itertools::Itertools as _;
use repo_fixture::TestRepo;

use crate::{ChangedFile, ChangedPaths, Config, Contents, LiveStack, Notification, Range, Revset, Stack, Workspace};

/// The limit of the tests' reads, which no file of the tests reaches.
pub(crate) const READ_LIMIT: u64 = 1 << 20;

/// Opens the workspace at `path` with jj's defaults and without the user's config, so that the tests don't depend on
/// the config of whoever runs them.
pub(crate) async fn open(path: &Path) -> Workspace {
    Workspace::open(path, Config::from_environment().with_user_config([]))
        .await
        .expect("the workspace opens")
}

/// Opens the workspace at `path` as [`open`] does, and loads a live stack of `range` in it.
pub(crate) async fn open_live(path: &Path, range: Range) -> LiveStack {
    open(path).await.open_live(range).await.expect("the stack loads")
}

/// Returns the notification of a change of the working copy at `paths`, without a change of the repository.
pub(crate) fn paths_changed(paths: &[&str]) -> Notification {
    Notification {
        repository_changed: false,
        paths: ChangedPaths::Paths(
            paths
                .iter()
                .map(|&path| model::RepoPath::new(path).expect("the path is valid"))
                .collect(),
        ),
    }
}

/// Returns the notification of a change of the repository and of the working copy at `paths`.
pub(crate) fn repository_changed(paths: &[&str]) -> Notification {
    Notification {
        repository_changed: true,
        ..paths_changed(paths)
    }
}

/// Returns the notification of a change of the repository and of any file in the working copy.
pub(crate) fn everything_changed() -> Notification {
    Notification {
        repository_changed: true,
        paths: ChangedPaths::Unknown,
    }
}

/// Loads the stack of `range` in the workspace at `path`.
pub(crate) async fn load(path: &Path, range: Range) -> Stack {
    open_live(path, range).await.stack().clone()
}

/// Returns the revset of `commits`.
pub(crate) fn revset(commits: &[&repo_fixture::Commit]) -> Revset {
    Revset::from(commits.iter().map(|commit| commit.change_id().to_string()).join(" | "))
}

/// Returns the change IDs of the commits of `stack`, in its order.
pub(crate) fn change_ids(stack: &Stack) -> Vec<String> {
    stack
        .commits()
        .iter()
        .map(|commit| commit.metadata.change_id.to_string())
        .collect()
}

/// Returns the index of `commit` in `stack`.
pub(crate) fn index_of(stack: &Stack, commit: &repo_fixture::Commit) -> usize {
    stack
        .commits()
        .iter()
        .position(|stack_commit| stack_commit.metadata.change_id == commit.change_id())
        .expect("the commit is in the stack")
}

/// Returns the paths of `files`.
pub(crate) fn paths(files: &[ChangedFile]) -> Vec<String> {
    files.iter().map(|file| file.path.to_string()).collect()
}

/// Returns the path of each file in `files`, with its contents before and after the change.
pub(crate) async fn contents(
    workspace: &Workspace,
    files: &[ChangedFile],
) -> Vec<(String, Option<String>, Option<String>)> {
    let mut contents = Vec::new();

    for file in files {
        let read = async |version| {
            let Contents::Bytes(bytes) = workspace
                .read(&file.path, version, READ_LIMIT)
                .await
                .expect("the file can be read")
            else {
                panic!("the file is small");
            };
            String::from_utf8(bytes).expect("the file is text")
        };

        let before = match file.change.before() {
            Some(version) => Some(read(version).await),
            None => None,
        };
        let after = match file.change.after() {
            Some(version) => Some(read(version).await),
            None => None,
        };

        contents.push((file.path.to_string(), before, after));
    }

    contents
}

/// A repository with merges, whose working-copy commit is `top`:
///
/// ```text
/// @  top
/// ○  merge      resolves the conflict in `a` and appends to `shared`
/// ├─╮
/// │ │ ○  unresolved   a merge of the same parents that keeps the conflict
/// ╭─┬─╯
/// │ ○  right    changes the last line of `shared` and `a`
/// ○ │  left     changes the first line of `shared` and `a`, and adds `l`
/// ├─╯
/// ◆  trunk
/// ```
pub(crate) struct Merges {
    pub(crate) repo: TestRepo,
    pub(crate) left: repo_fixture::Commit,
    pub(crate) right: repo_fixture::Commit,
    pub(crate) merge: repo_fixture::Commit,
    pub(crate) unresolved: repo_fixture::Commit,
    pub(crate) top: repo_fixture::Commit,
}

impl Merges {
    pub(crate) fn new() -> Self {
        let repo = TestRepo::build_once(|| {
            let mut repo = TestRepo::init();
            let trunk = repo.commit(
                &[&repo.root_commit()],
                "trunk",
                &[("shared", Some("1\n2\n3\n4\n5\n")), ("a", Some("base\n"))],
            );
            repo.set_trunk(&trunk);

            let left = repo.commit(
                &[&trunk],
                "left",
                &[
                    ("shared", Some("L\n2\n3\n4\n5\n")),
                    ("a", Some("left\n")),
                    ("l", Some("l\n")),
                ],
            );
            let right = repo.commit(
                &[&trunk],
                "right",
                &[("shared", Some("1\n2\n3\n4\nR\n")), ("a", Some("right\n"))],
            );
            let merge = repo.commit(
                &[&left, &right],
                "merge",
                &[("shared", Some("L\n2\n3\n4\nR\nM\n")), ("a", Some("merged\n"))],
            );
            repo.commit(&[&left, &right], "unresolved", &[]);
            let top = repo.commit(&[&merge], "top", &[("t", Some("t\n"))]);
            repo.edit(&top);

            repo
        });

        Self {
            left: repo.find("left"),
            right: repo.find("right"),
            merge: repo.find("merge"),
            unresolved: repo.find("unresolved"),
            top: repo.find("top"),
            repo,
        }
    }

    /// The range from `trunk()` to `@` and `unresolved`, which holds all commits.
    pub(crate) fn range(&self) -> Range {
        Range {
            head: Revset::from(format!("@ | {}", self.unresolved.change_id())),
            ..Range::default()
        }
    }
}
