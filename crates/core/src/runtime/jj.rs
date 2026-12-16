//! The task that owns the work on the repository: it opens the workspace, watches it, and keeps the stack of the range
//! that the app asks for up to date in a live stack, which snapshots the working copy when its files change and loads
//! again when jj changes the repository. The notifications that arrive while the live stack works are merged into
//! one, so that a burst of writes costs one snapshot.
//!
//! A snapshot that may have copied or renamed files first shows the copies that the last tracking of copies found. The
//! task tracks the snapshot's own copies beside the live stack's work, one tracking at a time and only for the latest
//! snapshot that waits for one, and then sends the stack again with the copies that it found.

use std::{
    cell::OnceCell,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

use futures::future::BoxFuture;
use jujuba_repo::{
    BackendError, ChangedPaths, Config, ConfigId, LiveStack, LoadError, Notification, OpenError, Range, TrackedCopies,
    WatchError, Watcher, Workspace,
};
use tokio::{
    sync::mpsc,
    task::{JoinHandle, JoinSet},
};

use crate::{
    app::{Event, LoadFailure, WorkspaceInfo},
    runtime::{Job, Outbox},
};

/// Starts the task, in `tasks`, that opens the workspace at `path` with `config`, puts it in `workspace` for the diff
/// workers, and then carries out the commands that it receives and applies the watcher's notifications, sending the
/// results to `outbox`.
///
/// The diff workers keep reading through the first workspace after a switch, because all workspaces of a repository
/// share its store.
pub(super) fn spawn(
    tasks: &mut JoinSet<()>,
    path: PathBuf,
    config: Config,
    workspace: Arc<OnceLock<Workspace>>,
    outbox: &Outbox,
) -> mpsc::UnboundedSender<(Command, Job)> {
    let (commands, mut received_commands) = mpsc::unbounded_channel::<(Command, Job)>();
    let opening = outbox.start();
    let outbox = outbox.clone();

    tasks.spawn(async move {
        let mut current = {
            let job = opening;
            match open(&path, config.clone()).await {
                Ok((opened, info)) => {
                    workspace.get_or_init(|| opened.clone());
                    job.send(Event::WorkspaceOpened(Ok(info)));
                    WorkspaceReview::new(opened)
                }
                Err(error) => return job.send(Event::WorkspaceOpened(Err(error))),
            }
        };

        let (notifications, mut received_notifications) =
            mpsc::unbounded_channel::<(Result<Notification, WatchError>, Job)>();
        let watch = |workspace: &Workspace| {
            let (notifications, outbox) = (notifications.clone(), outbox.clone());
            let workspace = workspace.clone();
            let job = outbox.start();

            tokio::task::spawn_blocking(move || {
                workspace
                    .watch(move |notification| {
                        let _ = notifications.send((notification, outbox.start()));
                    })
                    .map_err(|error| job.send(Event::WatchFailed(error)))
                    .ok()
            })
        };
        let mut tracking: Option<(Tracking, Job)> = None;

        loop {
            if tracking.is_none()
                && let Some(next) = current.live.as_mut().and_then(LiveStack::take_copy_tracking)
            {
                tracking = Some((Box::pin(next.run()), outbox.start()));
            }

            let (mut new_range, mut switch, mut notification) = (None, None, Notification::default());
            // The work of each message counts as running until the update that it caused sent its stack.
            let mut jobs = Vec::new();
            let mut command = |command: Command, job: Job, jobs: &mut Vec<Job>| {
                match command {
                    Command::Review(range) => new_range = Some(range),
                    Command::Switch { path, range } => switch = Some((path, range)),
                }

                jobs.push(job);
            };

            tokio::select! {
                received = received_commands.recv() => match received {
                    Some((received, job)) => command(received, job, &mut jobs),
                    // The runtime is gone.
                    None => return,
                },
                Some((received, job)) = received_notifications.recv() => {
                    merge(&mut notification, received, &job);
                    jobs.push(job);
                }
                copies = async { tracking.as_mut().expect("a tracking runs").0.as_mut().await }, if tracking.is_some() => {
                    let (_, job) = tracking.take().expect("a tracking runs");
                    // A tracking that fails leaves the stack with the copies that the last one found.
                    if let (Ok(copies), Some(live)) = (copies, current.live.as_mut()) {
                        apply_copies(live, copies, &job).await;
                    }
                    continue;
                }
            }

            while let Ok((received, job)) = received_commands.try_recv() {
                command(received, job, &mut jobs);
            }

            while let Ok((received, job)) = received_notifications.try_recv() {
                merge(&mut notification, received, &job);
                jobs.push(job);
            }

            let job = &jobs[0];

            if let Some((path, range)) = switch {
                match open(&path, config.clone()).await {
                    Ok((opened, info)) => {
                        current = WorkspaceReview::new(opened);
                        job.send(Event::Switched(Ok(info)));
                        tracking = None;
                        new_range = new_range.or(Some(range));
                    }
                    Err(error) => job.send(Event::Switched(Err(error))),
                }
            }

            if let Some(range) = new_range {
                if current.watcher.get().is_none() {
                    let watcher = watch(&current.workspace);
                    current.start(range, watcher, job).await;
                    // A jj operation or file edit during registration may have gone unnoticed.
                    notification.repository_changed = true;
                } else {
                    current.review_range(range, job).await;
                }
                notification.paths = ChangedPaths::Unknown;
            }

            if let Some(live) = &mut current.live
                && let Some(result) = live.apply(notification).await.transpose()
            {
                let result = result.map_err(|error| failure(error, Some(live)));
                job.send(Event::StackLoaded(Box::new(result)));
            }
        }
    });

    commands
}

/// What the app asks of the task.
#[derive(Debug)]
pub(super) enum Command {
    /// Review the commits of this range: load its stack, and keep it up to date.
    Review(Range),

    /// Review `range` in the workspace at `path` instead.
    Switch { path: PathBuf, range: Range },
}

/// The tracking of the copies of a snapshot, which runs beside the live stack's work.
type Tracking = BoxFuture<'static, Result<TrackedCopies, BackendError>>;

/// The stack and watcher for the workspace under review. Switching workspaces drops both together.
struct WorkspaceReview {
    workspace: Workspace,
    live: Option<LiveStack>,
    /// Set after the first watch registration attempt, even if it failed.
    watcher: OnceCell<Option<Watcher>>,
}

impl WorkspaceReview {
    fn new(workspace: Workspace) -> Self {
        Self {
            workspace,
            live: None,
            watcher: OnceCell::new(),
        }
    }

    /// Shows the recorded stack during watch registration. Waits for registration before the caller snapshots the
    /// working copy.
    async fn start(&mut self, range: Range, watcher: JoinHandle<Option<Watcher>>, job: &Job) {
        if let Ok(live) = self.workspace.open_live(range.clone()).await {
            job.send(Event::StackLoaded(Box::new(Ok(live.stack().clone()))));
            self.live = Some(live);
        }

        let watcher = watcher.await.expect("the watcher task completes");
        self.watcher.get_or_init(|| watcher);

        if self.live.is_none() {
            // An operation during registration may have made the range valid.
            self.review_range(range, job).await;
        }
    }

    /// Shows files from the new range before the next snapshot. If the range fails to load, keeps the previous stack.
    async fn review_range(&mut self, range: Range, job: &Job) {
        let stack = match &mut self.live {
            Some(live) => live.set_range(range).await,
            None => self
                .workspace
                .open_live(range)
                .await
                .map(|live| self.live.insert(live).stack().clone()),
        };
        let stack = stack.map_err(|error| failure(error, self.live.as_ref()));
        job.send(Event::StackLoaded(Box::new(stack)));
    }
}

/// Opens the workspace at `path` with `config`, and returns it with what the app needs to know of it.
async fn open(path: &Path, config: Config) -> Result<(Workspace, WorkspaceInfo), OpenError> {
    // The workspace reads its settings from the file that the config ID names, so the ID must exist before it opens.
    let config_id = ConfigId::find_or_create(path, config.clone()).await?;
    let workspace = Workspace::open(path, config).await?;
    let info = WorkspaceInfo {
        name: workspace.name().to_owned(),
        config_id,
    };

    Ok((workspace, info))
}

/// Merges `received` into `notification`. A failure of the watcher is reported to the app, and makes the live stack
/// load again and examine every file, because the watcher may have missed changes.
fn merge(notification: &mut Notification, received: Result<Notification, WatchError>, job: &Job) {
    let received = received.unwrap_or_else(|error| {
        job.send(Event::WatchFailed(error));

        Notification {
            repository_changed: true,
            paths: ChangedPaths::Unknown,
        }
    });
    notification.merge(received);
}

/// Gives `copies`, which a tracking found, to `live`, and sends the stack with them to `job` if they change it.
async fn apply_copies(live: &mut LiveStack, copies: TrackedCopies, job: &Job) {
    match live.apply_copies(copies).await {
        Ok(Some(stack)) => job.send(Event::StackLoaded(Box::new(Ok(stack)))),
        Ok(None) => {}
        Err(error) => job.send(Event::StackLoaded(Box::new(Err(failure(error, Some(live)))))),
    }
}

/// The failure of a load with `error`, after which the task still reviews the range of `live`, if it has a live stack.
fn failure(error: LoadError, live: Option<&LiveStack>) -> LoadFailure {
    LoadFailure {
        error,
        still_under_review: live.map(|live| live.stack().range().clone()),
    }
}
