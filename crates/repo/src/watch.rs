use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    time::Duration,
};

use jujuba_model::RepoPath;
use notify_debouncer_mini::{
    DebounceEventResult, DebouncedEventBatch, Debouncer, new_debouncer_opt,
    notify::{self, EventKindMask, RecommendedWatcher, RecursiveMode},
};

use crate::{ChangedPaths, Notification, Workspace};

#[cfg(test)]
mod tests;

impl Workspace {
    /// Watches the workspace, and calls `on_notification` on a thread of the watcher with each notification, which a
    /// [`LiveStack`](crate::LiveStack) applies, or with an error of the file system watcher.
    ///
    /// Changes that happen within 50 ms of each other are reported together, so that a burst of writes, such as a
    /// formatter rewriting many files, causes one snapshot.
    ///
    /// On Linux, notify watches each directory of the workspace with inotify, also the ignored ones, such as a build's
    /// output, and jj's and Git's stores. notify skips the targets of symlinks, because jj tracks the links
    /// themselves. The call still takes as long as a walk of the workspace's directories, and a large workspace can
    /// reach the inotify limit (`fs.inotify.max_user_watches`).
    pub fn watch(
        &self,
        mut on_notification: impl FnMut(Result<Notification, WatchError>) + Send + 'static,
    ) -> Result<Watcher, WatchError> {
        let op_heads = self.repo_path().join("op_heads").join("heads");
        let paths = WatchedPaths {
            root: self.root().to_owned(),
            op_heads: op_heads.clone(),
            state: self.state_path().to_owned(),
            hidden: [self.root().join(".jj"), self.root().join(".git")],
        };

        let config = notify_debouncer_mini::Config::default()
            .with_timeout(Duration::from_millis(50))
            .with_batch_mode(true)
            .with_notify_config(
                notify::Config::default()
                    // Keep the debouncer's default event mask, which excludes file access.
                    .with_event_kinds(EventKindMask::CORE)
                    .with_follow_symlinks(false),
            );

        let mut debouncer = new_debouncer_opt(config, move |result: DebounceEventResult| {
            let notification = match result {
                Ok(DebouncedEventBatch::Events(events)) => paths
                    .notification(events.iter().map(|event| event.path.as_path()))
                    .map(Ok),

                // The watcher missed events, which may include a change of the operation heads.
                Ok(DebouncedEventBatch::Rescan) => Some(Ok(Notification {
                    repository_changed: true,
                    paths: ChangedPaths::Unknown,
                })),

                // `DebouncedEventBatch` is non-exhaustive.
                Ok(_) => None,

                Err(error) => Some(Err(WatchError(error))),
            };

            if let Some(notification) = notification {
                on_notification(notification);
            }
        })?;

        debouncer.watcher().watch(self.root(), RecursiveMode::Recursive)?;

        // A linked workspace stores its operation heads in another workspace. Either metadata directory can also
        // be reached through a symlink, which the recursive watch skips.
        debouncer.watcher().watch(&op_heads, RecursiveMode::NonRecursive)?;
        debouncer
            .watcher()
            .watch(self.state_path(), RecursiveMode::NonRecursive)?;

        Ok(Watcher { _debouncer: debouncer })
    }
}

/// Watches a workspace and reports its changes, until it is dropped.
#[must_use = "the watcher stops when it is dropped"]
pub struct Watcher {
    _debouncer: Debouncer<RecommendedWatcher>,
}

/// An error that the file system watcher reported.
#[derive(Debug, thiserror::Error)]
#[error("Failed to watch the workspace")]
pub struct WatchError(#[from] notify::Error);

/// The paths whose changes a watcher reports, and how it tells them apart.
struct WatchedPaths {
    root: PathBuf,

    /// The directory of the operation heads, which changes when jj writes an operation.
    op_heads: PathBuf,

    /// jj's state of the working copy, `.jj/working_copy`.
    state: PathBuf,

    /// The directories in the workspace that hold no files of the working copy.
    hidden: [PathBuf; 2],
}

impl WatchedPaths {
    /// Returns the notification of the changes at `paths`, or `None` if the watcher ignores all of them.
    fn notification<'a>(&self, paths: impl IntoIterator<Item = &'a Path>) -> Option<Notification> {
        let mut repository_changed = false;
        let mut changed = BTreeSet::new();
        let mut root_changed = false;

        for path in paths {
            if path.starts_with(&self.op_heads) {
                repository_changed = true;
                continue;
            }

            // Of jj's files in `.jj/working_copy`, only `tree_state` and `checkout` hold its state. jj also writes
            // others, such as a temporary file that tells whether the file system supports the executable bit.
            if path.starts_with(&self.state) {
                repository_changed |= path
                    .file_name()
                    .is_some_and(|name| name == "tree_state" || name == "checkout");
                continue;
            }

            if self.hidden.iter().any(|hidden| path.starts_with(hidden)) {
                continue;
            }

            // jj can't track a file whose path isn't valid UTF-8.
            if let Ok(path) = path.strip_prefix(&self.root)
                && let Some(path) = path.to_str()
            {
                if path.is_empty() {
                    // The root directory has no path of a file, and its change doesn't say which of its files
                    // changed, so a snapshot examines all of them.
                    root_changed = true;
                } else {
                    changed.insert(RepoPath::new(path.replace(std::path::MAIN_SEPARATOR, "/")));
                }
            }
        }

        let paths = if root_changed {
            ChangedPaths::Unknown
        } else {
            ChangedPaths::Paths(changed)
        };
        (repository_changed || !paths.is_empty()).then_some(Notification {
            repository_changed,
            paths,
        })
    }
}
