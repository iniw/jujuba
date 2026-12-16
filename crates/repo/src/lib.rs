//! Reads the commits under review from a jj repository: the stack of a range such as `trunk()..@`, the files that each
//! commit changes and their contents, with the working copy snapshotted in memory. It also watches the workspace for
//! changes, and reads the repository with the same configuration that `jj` reads, without disturbing the `jj` commands
//! that run in it (see [`Workspace`]).
//!
//! jj is the source of truth for everything in the repository, and jujuba only reads it. Nothing in this crate writes
//! commits, moves bookmarks, snapshots back to disk or mutates jj's operation log. Even reading the working copy takes
//! an in-memory snapshot (see [`WorkingCopy`]) so the user's or agent's `jj` commands never contend with jujuba.
//!
//! The functions that read the repository are async, and no future of the crate blocks the thread that polls it, so
//! that the app can run them as tasks of its runtime. jj-lib's own futures block, so they run on tokio's threads for
//! blocking work.

pub use jj_lib::backend::BackendError;
pub use jujuba_model::CommitId;

pub use crate::{
    branches::Branch,
    config::{Config, ConfigError, ConfigId},
    content::{ContentId, Contents, FileKind, FileVersion, InvalidContentId, ReadError},
    copies::{CopyKind, CopySource, CopyTracking, TrackedCopies},
    evolution::{EntryId, EvolutionEntry, EvolutionError, Interdiff, ListedEvolution, Origin, ReviewedCommit},
    fold::{FoldError, FoldStep, FoldedFile},
    live::{LiveStack, Notification},
    range::{Range, RangeEnd, RangeError, Revset, RevsetError},
    resolve::ResolveError,
    rewrites::RewritesError,
    stack::{ChangedFile, Commit, CommitMetadata, FileChange, Parent, Stack},
    watch::{WatchError, Watcher},
    working_copy::{ChangedPaths, SnapshotError, WorkingCopy, WorkingCopyFiles},
    workspace::{LoadError, OpenError, Workspace},
    workspaces::{WorkspaceSummary, WorkspacesError},
};

mod branches;
mod config;
mod content;
mod convert;
mod copies;
mod evolution;
mod fold;
mod live;
mod range;
mod resolve;
mod rewrites;
mod selection;
mod stack;
#[cfg(test)]
mod test_support;
mod watch;
mod working_copy;
mod workspace;
mod workspaces;

// The app keeps workspaces, live stacks and stacks in its tasks, and sends stacks to the UI thread.
const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Workspace>();
    assert_send_sync::<LiveStack>();
    assert_send_sync::<Stack>();
};

// The app spawns the futures of the functions that read the repository on its multithreaded runtime.
fn _assert_futures_are_send(
    workspace: &Workspace,
    live: &mut LiveStack,
    stack: &Stack,
    path: &jujuba_model::RepoPath,
    version: &FileVersion,
    entry: &EvolutionEntry,
) {
    fn assert_send<T: Send>(_: T) {}

    assert_send(ConfigId::find_or_create(
        std::path::Path::new(""),
        Config::from_environment(),
    ));
    assert_send(Workspace::open(std::path::Path::new(""), Config::from_environment()));
    assert_send(workspace.open_live(Range::default()));
    assert_send(live.apply(Notification::default()));
    assert_send(live.set_range(Range::default()));

    if let Some(tracking) = live.take_copy_tracking() {
        assert_send(tracking.run());
    }

    assert_send(workspace.read(path, version, 0));
    assert_send(workspace.read_content(path, &version.content_id(), 0));
    assert_send(stack.diff(0..=0));
    assert_send(stack.list_commits(&Revset::from("@"), 1));
    assert_send(stack.workspaces());
    assert_send(stack.branches(1));
    assert_send(stack.evolution(0, 1));
    assert_send(stack.rewritten_into([]));
    assert_send(stack.moved_files(&stack.commits()[0].metadata.commit_id, 0));
    assert_send(stack.folded_files(0));
    assert_send(stack.interdiff(entry));
    assert_send(stack.entry_changes_commit(0, entry));
}
