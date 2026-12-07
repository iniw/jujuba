use std::{
    fs,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver},
    time::Duration,
};

use model::RepoPath;
use repo_fixture::TestRepo;

use super::WatchedPaths;
use crate::{ChangedPaths, Notification, Watcher, test_support::open};

/// Starts a watcher of the workspace at `root`. It returns once the watcher reports a write after it started, because
/// a watcher may still report changes from before it started.
async fn watch(root: &Path) -> (Watcher, Receiver<Notification>) {
    let (sender, receiver) = mpsc::channel();
    let watcher = open(root)
        .await
        .watch(move |notification| {
            let _ = sender.send(notification.expect("the watcher works"));
        })
        .expect("the watcher starts");

    fs::write(root.join("started"), "").expect("the file can be written");
    notifications_until(&receiver, |notification| reports(notification, "started"));

    (watcher, receiver)
}

/// Returns the notifications of the watcher, until it sends one that `is_last` accepts.
fn notifications_until(
    receiver: &Receiver<Notification>,
    is_last: impl Fn(&Notification) -> bool,
) -> Vec<Notification> {
    /// How long a test waits for the watcher's notification, which is far longer than the watcher should take.
    const TIMEOUT: Duration = Duration::from_secs(10);

    let mut notifications = Vec::new();

    loop {
        let notification = receiver
            .recv_timeout(TIMEOUT)
            .expect("the watcher sends the notification");
        let last = is_last(&notification);
        notifications.push(notification);

        if last {
            return notifications;
        }
    }
}

/// Returns whether `notification` reports that the file at `path` changed.
fn reports(notification: &Notification, path: &str) -> bool {
    matches!(
        &notification.paths,
        ChangedPaths::Paths(paths) if paths.contains(&RepoPath::new(path).expect("the path is valid"))
    )
}

#[tokio::test]
async fn the_watcher_reports_a_file_written_in_the_working_copy() {
    let repo = TestRepo::init();
    let (_watcher, receiver) = watch(repo.root()).await;

    repo.write("dir/a", "a\n");

    notifications_until(&receiver, |notification| reports(notification, "dir/a"));
}

#[tokio::test]
async fn the_watcher_reports_an_operation_as_a_change_of_the_repository() {
    let mut repo = TestRepo::init();
    let (_watcher, receiver) = watch(repo.root()).await;

    let root_commit = repo.root_commit();
    repo.commit(&[&root_commit], "commit", &[("a", Some("a\n"))]);

    notifications_until(&receiver, |notification| notification.repository_changed);
}

#[tokio::test]
async fn the_watcher_ignores_the_files_of_jj_and_git() {
    let repo = TestRepo::init();
    let (_watcher, receiver) = watch(repo.root()).await;

    fs::write(repo.root().join(".jj").join("file"), "").expect("the file can be written");
    fs::write(repo.root().join(".git").join("file"), "").expect("the file can be written");
    repo.write("a", "a\n");

    let notifications = notifications_until(&receiver, |notification| reports(notification, "a"));
    for notification in notifications {
        let Notification {
            repository_changed: false,
            paths: ChangedPaths::Paths(paths),
        } = notification
        else {
            panic!("only files of the working copy changed: {notification:?}");
        };
        assert!(
            paths
                .iter()
                .all(|path| !path.as_ref().starts_with(".jj") && !path.as_ref().starts_with(".git")),
            "{paths:?}"
        );
    }
}

#[tokio::test]
async fn the_watcher_of_a_second_workspace_reports_the_operations_of_the_repository() {
    let mut repo = TestRepo::init();
    let root_commit = repo.root_commit();
    let root = repo.add_workspace("second", &root_commit);
    let (_watcher, receiver) = watch(&root).await;

    repo.commit(&[&root_commit], "commit", &[]);

    notifications_until(&receiver, |notification| notification.repository_changed);
}

/// A change of the root directory doesn't say which of its files changed.
#[test]
fn a_change_of_the_root_asks_for_a_snapshot_of_all_files() {
    let paths = WatchedPaths {
        root: PathBuf::from("/w"),
        op_heads: PathBuf::from("/w/.jj/repo/op_heads/heads"),
        state: PathBuf::from("/w/.jj/working_copy"),
        hidden: [PathBuf::from("/w/.jj"), PathBuf::from("/w/.git")],
    };

    let notification = paths.notification([Path::new("/w/a"), Path::new("/w")]);

    assert_eq!(
        notification,
        Some(Notification {
            repository_changed: false,
            paths: ChangedPaths::Unknown,
        })
    );
}
