use std::{
    fs,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver},
    time::Duration,
};

use jujuba_model::RepoPath;
use jujuba_repo_fixture::TestRepo;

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
        ChangedPaths::Paths(paths) if paths.contains(&RepoPath::new(path))
    )
}

#[tokio::test]
async fn the_watcher_reports_a_file_written_in_the_working_copy() {
    let repo = TestRepo::init();
    // inotify can report a new directory before it starts watching the files inside it.
    repo.write("dir/a", "");
    let (_watcher, receiver) = watch(repo.root()).await;

    repo.write("dir/a", "a\n");

    notifications_until(&receiver, |notification| reports(notification, "dir/a"));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_watcher_reports_changes_to_a_symlink_but_skips_its_target() {
    use std::os::unix::fs::symlink;

    let repo = TestRepo::init();
    let outside = tempfile::tempdir().expect("the directory can be created");
    let link = repo.root().join("link");
    symlink(outside.path(), &link).expect("the symlink can be created");
    let (_watcher, receiver) = watch(repo.root()).await;

    fs::write(outside.path().join("file"), "").expect("the file can be written");
    fs::remove_file(&link).expect("the symlink can be removed");

    let notifications = notifications_until(&receiver, |notification| reports(notification, "link"));
    assert!(
        notifications
            .iter()
            .all(|notification| !reports(notification, "link/file")),
        "{notifications:?}"
    );
}

#[tokio::test]
async fn the_watcher_reports_an_operation_as_a_change_of_the_repository() {
    let mut repo = TestRepo::init();
    let (_watcher, receiver) = watch(repo.root()).await;

    let root_commit = repo.root_commit().await;
    repo.commit(&[&root_commit], "commit", &[("a", Some("a\n"))]);

    notifications_until(&receiver, |notification| notification.repository_changed);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_watcher_reports_repository_changes_through_symlinked_metadata_directories() {
    use std::os::unix::fs::symlink;

    let mut repo = TestRepo::init();
    let outside = tempfile::tempdir().expect("the directory can be created");
    let jj = repo.root().join(".jj");
    for (name, directory) in [("working_copy", "working_copy"), ("heads", "repo/op_heads/heads")] {
        let link = jj.join(directory);
        let target = outside.path().join(name);
        fs::rename(&link, &target).expect("the metadata can be moved");
        symlink(&target, &link).expect("the symlink can be created");
    }
    let (_watcher, receiver) = watch(repo.root()).await;

    let checkout = outside.path().join("working_copy/checkout");
    let contents = fs::read(&checkout).expect("the checkout state can be read");
    fs::write(&checkout, contents).expect("the checkout state can be written");
    notifications_until(&receiver, |notification| notification.repository_changed);

    let root_commit = repo.root_commit().await;
    repo.commit(&[&root_commit], "commit", &[]);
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
    let root_commit = repo.root_commit().await;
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
