use std::sync::Arc;

use jj_lib::{operation::Operation, repo_path::RepoPathBuf};

use crate::{
    ChangedPaths, CopyTracking, Range, Stack, TrackedCopies, WorkingCopyFiles, Workspace,
    working_copy::{self, Snapshot, TreeStateStamp},
    workspace::{LoadError, on_blocking_thread},
};

#[cfg(test)]
mod tests;

impl Workspace {
    /// Loads the stack of `range`, and returns a live stack that keeps it up to date.
    ///
    /// The stack shows the files that jj recorded for the working-copy commit, in the state
    /// [`WorkingCopyFiles::Pending`], so that the app can show it before a snapshot of a large working copy completes.
    /// The next notification that the live stack applies takes the snapshot, so the app should apply one right away,
    /// such as one with [`ChangedPaths::Unknown`]. The app should start watching the workspace before it calls this,
    /// so that no change between the load and the start of the watcher goes unnoticed.
    pub async fn open_live(&self, range: Range) -> Result<LiveStack, LoadError> {
        let workspace = self.clone();
        let stack = on_blocking_thread(move || async move {
            let operation = workspace.current_operation().await?;
            let repo = workspace.load_at(&operation).await?;

            Stack::load(workspace, repo, range, None).await
        })
        .await?;

        Ok(LiveStack {
            state: State {
                stack,
                seen: Seen::Nothing,
                changed: ChangedPaths::default(),
                unapplied_repository_change: false,
                copies: None,
                tracking: None,
            },
        })
    }

    /// Snapshots the working copy, as [`snapshot`](Self::snapshot) does, and tries again when the snapshot fails.
    async fn snapshot_with_retries(
        &self,
        previous: Option<&Snapshot>,
        changed: &ChangedPaths,
    ) -> Result<(Snapshot, Option<Vec<RepoPathBuf>>), Arc<working_copy::SnapshotError>> {
        /// The number of times that a snapshot is tried before the working copy counts as
        /// [`WorkingCopyFiles::Failed`]. A file that disappears while the snapshot reads it, as the temporary files of
        /// an atomic write or of a build do, fails the snapshot, and the next try doesn't see the file anymore.
        const SNAPSHOT_TRIES: usize = 3;

        let mut tries = 1;
        loop {
            match self.snapshot(previous, changed).await {
                Ok(snapshot) => return Ok(snapshot),
                Err(error) if tries == SNAPSHOT_TRIES => return Err(Arc::new(error)),
                Err(_) => tries += 1,
            }
        }
    }
}

/// The stack of a range in a workspace, kept up to date as the repository and the working copy change.
///
/// It owns the latest stack and applies each notification to it, so that one task of the app does all the work on
/// the repository, one notification after the other. The stacks that it returns are values that the app can send to
/// other tasks.
#[derive(Debug)]
pub struct LiveStack {
    state: State,
}

impl LiveStack {
    /// The latest stack.
    pub fn stack(&self) -> &Stack {
        &self.state.stack
    }

    /// Applies `notification`, and returns the new stack, or `None` if the stack still shows the same.
    ///
    /// When jj wrote an operation, the stack loads again. It keeps the files of the commits that it already holds, and
    /// the snapshot examines only the changed files. Otherwise the stack only takes a snapshot, unless every changed
    /// path is ignored and untracked, as the files that a build writes are. A watcher reports a change of the
    /// repository both when jj writes an operation and when it writes its state of the working copy right after, and
    /// the second report usually finds the same stack.
    ///
    /// When the workspace's config changed, the stack opens the workspace again and loads with the new config.
    ///
    /// If the work fails or the future is dropped before it completes, the next notification applies what this one
    /// reported too: the next snapshot examines all files, because the paths that changed were lost with the work, and
    /// the stack looks for a new operation if this notification reported a change of the repository.
    pub async fn apply(&mut self, notification: Notification) -> Result<Option<Stack>, LoadError> {
        let changed = self
            .work(notification, async move |state, repository_changed| {
                state.apply(repository_changed).await
            })
            .await?;

        Ok(changed.then(|| self.state.stack.clone()))
    }

    /// Takes the tracking of the copies and renames that the latest stack's snapshot waits for, if any. Meanwhile the
    /// stack shows the copies that the last tracking found. The tracking doesn't need the live stack, so the app can
    /// run it while the live stack applies notifications, and then give its result to
    /// [`apply_copies`](Self::apply_copies).
    pub fn take_copy_tracking(&mut self) -> Option<CopyTracking> {
        self.state.tracking.take()
    }

    /// Keeps `copies`, which a [`CopyTracking`] found, for later snapshots, and returns the stack with them if it
    /// still shows the snapshot that they were tracked in and they change its files, or `None` otherwise.
    pub async fn apply_copies(&mut self, copies: TrackedCopies) -> Result<Option<Stack>, LoadError> {
        let changed = self
            .work(Notification::default(), async move |state, _| {
                let stack = state.stack.with_tracked_copies(&copies).await?;
                state.copies = Some(copies);
                let changed = stack.is_some();

                if let Some(stack) = stack {
                    state.stack = stack;
                }

                Ok(changed)
            })
            .await?;

        Ok(changed.then(|| self.state.stack.clone()))
    }

    /// Loads the stack of another range.
    ///
    /// The working-copy commit, if it is in the range, shows the previous snapshot if it still holds, and otherwise
    /// the files that jj recorded, in the state [`WorkingCopyFiles::Pending`], as after
    /// [`open_live`](Workspace::open_live), so that a new range doesn't wait for a snapshot of a large working copy.
    /// The next notification takes the snapshot.
    pub async fn set_range(&mut self, range: Range) -> Result<Stack, LoadError> {
        self.work(Notification::default(), async move |state, _| {
            state.set_range(range).await
        })
        .await?;

        Ok(self.state.stack.clone())
    }

    /// Runs `work` on a copy of the state, with what `notification` reports added to it, on a thread for blocking
    /// work, and keeps the copy if the work succeeds. `work` gets whether the repository may have changed.
    ///
    /// Until the work succeeds, any path counts as changed and the repository as changed, because what the
    /// notification reports goes with work that fails or whose future is dropped.
    async fn work<T: Send + 'static>(
        &mut self,
        notification: Notification,
        work: impl AsyncFnOnce(&mut State, bool) -> Result<T, LoadError> + Send + 'static,
    ) -> Result<T, LoadError> {
        let mut changed = std::mem::replace(&mut self.state.changed, ChangedPaths::Unknown);
        changed.extend(notification.paths);
        let repository_changed =
            std::mem::replace(&mut self.state.unapplied_repository_change, true) || notification.repository_changed;
        let mut state = State {
            changed,
            unapplied_repository_change: false,
            ..self.state.clone()
        };

        let (state, output) = on_blocking_thread(move || async move {
            let output = work(&mut state, repository_changed).await?;

            Ok::<_, LoadError>((state, output))
        })
        .await?;
        self.state = state;

        Ok(output)
    }
}

/// What a watcher saw change in a workspace, which a [`LiveStack`] applies.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Notification {
    /// Whether jj may have changed the repository or its state of the working copy, for example because it wrote an
    /// operation. When it is `false`, the watcher saw no change by jj, but the live stack still notices a new state of
    /// the working copy.
    pub repository_changed: bool,

    /// The paths of the working copy that changed.
    pub paths: ChangedPaths,
}

impl Notification {
    /// Adds what `other` reports, as if the two notifications were one.
    pub fn merge(&mut self, other: Self) {
        self.repository_changed |= other.repository_changed;
        self.paths.extend(other.paths);
    }
}

/// What a live stack knows. The work of a notification changes a copy of it on a thread for blocking work, and the
/// live stack keeps the copy if the work succeeds.
#[derive(Clone, Debug)]
struct State {
    stack: Stack,
    seen: Seen,

    /// The paths that changed since the last snapshot. A failed snapshot keeps them for the next one.
    changed: ChangedPaths,

    /// Whether a notification reported a change of the repository that no work applied, because the work failed or
    /// its future was dropped.
    unapplied_repository_change: bool,

    /// The copies and renames that the last tracking found in a snapshot, which later snapshots show until their own
    /// tracking finds theirs.
    copies: Option<TrackedCopies>,

    /// The tracking of copies that the stack's snapshot waits for, until the app takes it.
    tracking: Option<CopyTracking>,
}

impl State {
    /// Applies a notification, as [`LiveStack::apply`] describes, and returns whether the stack changed.
    async fn apply(&mut self, repository_changed: bool) -> Result<bool, LoadError> {
        let workspace = self.stack.workspace().clone();
        if workspace.settings_changed() {
            self.reload_with_new_settings(self.stack.range().clone()).await?;
            return Ok(true);
        }

        // jj writes a new state of the working copy when it snapshots the working copy or checks out another commit,
        // also when it updates a stale workspace without a new operation.
        let stamp = TreeStateStamp::read(&workspace).ok().flatten();
        let tree_state_changed = match &self.seen {
            Seen::Snapshot(snapshot) => Some(snapshot.stamp) != stamp,
            Seen::Stale(stale_stamp) => Some(*stale_stamp) != stamp,
            Seen::Nothing => false,
        };

        // jj writes an operation before its state of the working copy, so a new state may belong to an operation that
        // the watcher hasn't reported yet. A stale working copy may also come from an operation that the watcher
        // reported before the live stack loaded, so the live stack looks for a new operation as long as it is stale.
        if repository_changed || tree_state_changed || matches!(self.seen, Seen::Stale(_)) {
            let operation = workspace.current_operation().await?;
            if operation.id() != self.stack.repo().op_id() {
                self.reload(&operation, self.stack.range().clone(), stamp, true).await?;
                return Ok(true);
            }
        }

        let nothing_to_examine = match self.stack.working_copy() {
            None => true,
            Some(_) if tree_state_changed => false,
            Some(working_copy) => match (&working_copy.files, &self.seen, &self.changed) {
                (WorkingCopyFiles::Snapshot { .. }, Seen::Snapshot(previous), ChangedPaths::Paths(paths)) => {
                    paths.is_empty() || previous.ignores(&workspace, paths).await.unwrap_or(false)
                }

                // A snapshot of a stale working copy would start from another commit's files. The next snapshot after
                // jj updates it examines all files, so the changed paths aren't needed.
                (WorkingCopyFiles::Stale, ..) => true,

                _ => false,
            },
        };
        if nothing_to_examine {
            self.changed = ChangedPaths::default();
            return Ok(false);
        }

        self.snapshot().await
    }

    /// Loads the stack of `range`, as [`LiveStack::set_range`] describes.
    async fn set_range(&mut self, range: Range) -> Result<(), LoadError> {
        let workspace = self.stack.workspace().clone();
        if workspace.settings_changed() {
            return self.reload_with_new_settings(range).await;
        }

        let operation = workspace.current_operation().await?;
        let stamp = TreeStateStamp::read(&workspace).ok().flatten();

        self.reload(&operation, range, stamp, false).await
    }

    /// Opens the workspace again and loads the stack of `range` with its new settings, with a snapshot of the working
    /// copy if the working-copy commit is in it. The workspace that is opened again has its own store, whose trees
    /// can't be compared with those of the old one, so the new stack keeps nothing of the old stack and its snapshot.
    async fn reload_with_new_settings(&mut self, range: Range) -> Result<(), LoadError> {
        let workspace = self.stack.workspace().reopen()?;
        let operation = workspace.current_operation().await?;
        let repo = workspace.load_at(&operation).await?;
        let stack = Stack::load(workspace, repo, range, None).await?;
        self.seen = Seen::Nothing;
        self.copies = None;

        self.complete(stack, None, true).await
    }

    /// Loads the stack of `range` at `operation`, keeping the files of the commits that the stack holds, and completes
    /// it as [`complete`](Self::complete) does. `stamp` is the stamp of jj's state of the working copy before the load.
    async fn reload(
        &mut self,
        operation: &Operation,
        range: Range,
        stamp: Option<TreeStateStamp>,
        takes_snapshot: bool,
    ) -> Result<(), LoadError> {
        let workspace = self.stack.workspace().clone();
        let repo = workspace.load_at(operation).await?;
        let stack = Stack::load(workspace, repo, range, Some(&self.stack)).await?;

        self.complete(stack, stamp, takes_snapshot).await
    }

    /// Keeps `stack`, which was just loaded, with the files of the working copy if the working-copy commit is in it:
    /// the previous snapshot if nothing changed since, or else a new snapshot if `takes_snapshot`, or else the files
    /// that jj recorded, until the next notification takes the snapshot.
    async fn complete(
        &mut self,
        stack: Stack,
        stamp: Option<TreeStateStamp>,
        takes_snapshot: bool,
    ) -> Result<(), LoadError> {
        let Some(working_copy) = stack.working_copy() else {
            self.stack = stack;
            self.tracking = None;
            self.seen = Seen::Nothing;
            self.changed = ChangedPaths::default();
            return Ok(());
        };

        // Nothing changed in the working copy and in jj's state of it, so the previous snapshot still holds, as after
        // an operation of another workspace.
        if let Seen::Snapshot(previous) = &self.seen
            && self.changed.is_empty()
            && Some(previous.stamp) == stamp
            && previous.base.tree_ids() == stack.commits()[working_copy.index].recorded().tree_ids()
        {
            (self.stack, self.tracking) = stack
                .with_snapshot(&previous.tree, None, previous.taken_at.clone(), self.copies.as_ref())
                .await?;
            return Ok(());
        }

        self.stack = stack;
        self.tracking = None;

        if takes_snapshot {
            self.snapshot().await?;
        }

        Ok(())
    }

    /// Snapshots the working copy, starting from the snapshot that the state saw, and returns whether the stack
    /// changed. The stack shows the snapshot, or, if the snapshot failed or found the working copy stale, the files
    /// that jj recorded, in the state [`WorkingCopyFiles::Failed`] or [`WorkingCopyFiles::Stale`].
    ///
    /// # Panics
    ///
    /// If the working-copy commit isn't in the stack.
    async fn snapshot(&mut self) -> Result<bool, LoadError> {
        let working_copy = self
            .stack
            .working_copy()
            .expect("the working-copy commit is in the stack");
        let index = working_copy.index;
        let shows_snapshot = matches!(working_copy.files, WorkingCopyFiles::Snapshot { .. });
        let shows_stale = matches!(working_copy.files, WorkingCopyFiles::Stale);

        let previous = match &self.seen {
            Seen::Snapshot(previous) => Some(previous.as_ref()),
            Seen::Stale(_) | Seen::Nothing => None,
        };
        let (snapshot, changed_since) = match self
            .stack
            .workspace()
            .snapshot_with_retries(previous, &self.changed)
            .await
        {
            Ok(snapshot) => snapshot,

            // The next snapshot starts from the same snapshot, and examines the same paths.
            Err(error) => {
                self.stack = self
                    .stack
                    .with_recorded_working_copy(WorkingCopyFiles::Failed { error });
                self.tracking = None;

                if let Seen::Stale(_) = self.seen {
                    self.seen = Seen::Nothing;
                }
                return Ok(true);
            }
        };

        self.changed = ChangedPaths::default();

        if snapshot.base.tree_ids() != self.stack.commits()[index].recorded().tree_ids() {
            // jj's state of the working copy belongs to another commit. The next snapshot examines all files, because
            // it starts from another state.
            self.seen = Seen::Stale(snapshot.stamp);

            if !shows_stale {
                self.stack = self.stack.with_recorded_working_copy(WorkingCopyFiles::Stale);
                self.tracking = None;
            }
            return Ok(!shows_stale);
        }

        let shows_same = shows_snapshot && snapshot.tree.tree_ids() == self.stack.commits()[index].tree().tree_ids();

        if !shows_same {
            let changed_since = changed_since.as_deref().filter(|_| shows_snapshot);
            (self.stack, self.tracking) = self
                .stack
                .with_snapshot(
                    &snapshot.tree,
                    changed_since,
                    snapshot.taken_at.clone(),
                    self.copies.as_ref(),
                )
                .await?;
        }

        self.seen = Seen::Snapshot(Arc::new(snapshot));

        Ok(!shows_same)
    }
}

/// What the live stack last saw of jj's state of the working copy.
#[derive(Clone, Debug)]
enum Seen {
    /// Nothing: the working-copy commit isn't in the stack, or no snapshot succeeded since the stack was loaded with
    /// new settings.
    Nothing,

    /// The last snapshot that succeeded, which the next snapshot starts from, also after later snapshots failed.
    Snapshot(Arc<Snapshot>),

    /// jj's state of the working copy belongs to another commit, and has this stamp. The live stack compares the stamp
    /// to notice when jj updates the state, which `jj workspace update-stale` does without a new operation.
    Stale(TreeStateStamp),
}
