use std::{
    collections::{BTreeSet, HashMap},
    fs, io,
    path::PathBuf,
    sync::{Arc, LazyLock},
    thread,
    time::SystemTime,
};

use futures::StreamExt as _;
use jiff::ZonedDateTime;
use jj_lib::{
    backend::BackendError,
    fsmonitor::FsmonitorSettings,
    gitignore::{GitIgnoreError, GitIgnoreFile},
    local_working_copy::{TreeState, TreeStateError},
    matchers::EverythingMatcher,
    merged_tree::MergedTree,
    repo_path::RepoPathBuf,
    working_copy,
};
use jujuba_model::RepoPath;

use crate::{convert, workspace::Workspace};

#[cfg(test)]
mod tests;

/// The working-copy commit of a [`Stack`](crate::Stack), and where its files come from.
///
/// The commits of the stack that descend from the working-copy commit show the files that jj would give them after it
/// rebased them onto the working-copy commit's files.
#[derive(Clone, Debug)]
pub struct WorkingCopy {
    /// The index of the commit in [`Stack::commits`](crate::Stack::commits).
    pub index: usize,

    pub files: WorkingCopyFiles,
}

/// Where the files of the working-copy commit of a [`Stack`](crate::Stack) come from.
#[derive(Clone, Debug)]
pub enum WorkingCopyFiles {
    /// A snapshot of the files in the working copy, taken at `taken_at`.
    Snapshot { taken_at: ZonedDateTime },

    /// jj's record, because no snapshot was taken since the stack loaded, as after
    /// [`Workspace::open_live`](crate::Workspace::open_live) or [`LiveStack::set_range`](crate::LiveStack::set_range).
    /// The live stack takes the snapshot when it applies the next notification.
    Pending,

    /// jj's record, because jj's state of the working copy belongs to another commit. This happens for a moment while
    /// `jj` updates the working copy, and for as long as the workspace is stale, for example after another workspace
    /// rewrote the working-copy commit.
    Stale,

    /// jj's record, because the snapshot failed several times in a row, for example because files kept disappearing
    /// while the snapshot read them. The next notification tries again.
    Failed { error: Arc<SnapshotError> },
}

/// An error that prevented a snapshot of the working copy.
#[derive(Debug, thiserror::Error)]
pub enum SnapshotError {
    #[error("The workspace has no file of jj's state of the working copy at {0}")]
    NoTreeState(PathBuf),

    #[error("Failed to read jj's state of the working copy")]
    ReadTreeState(#[source] io::Error),

    #[error("Failed to load jj's state of the working copy")]
    TreeState(#[from] TreeStateError),

    #[error("Failed to examine the files of the working copy")]
    Examine(#[from] working_copy::SnapshotError),

    #[error("Failed to read from the repository")]
    Backend(#[from] BackendError),

    #[error("Failed to read a `.gitignore` file")]
    GitIgnore(#[from] GitIgnoreError),
}

/// The paths of the working copy that changed, as a watcher reports them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChangedPaths {
    /// The files or directories at these paths changed. A directory stands for all files in it.
    Paths(BTreeSet<RepoPath>),

    /// Any file may have changed, for example because the watcher missed events, so a snapshot examines all of them.
    Unknown,
}

impl ChangedPaths {
    /// Adds the paths of `other`, as if the two reports were one.
    pub fn extend(&mut self, other: Self) {
        match (self, other) {
            (Self::Paths(paths), Self::Paths(mut other)) => paths.append(&mut other),
            (this, Self::Unknown) => *this = Self::Unknown,
            (Self::Unknown, Self::Paths(_)) => {}
        }
    }

    /// Returns whether no path changed.
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Paths(paths) if paths.is_empty())
    }
}

impl Default for ChangedPaths {
    fn default() -> Self {
        Self::Paths(BTreeSet::new())
    }
}

/// A snapshot of the files in the working copy, taken in memory on top of jj's state of the working copy.
#[derive(Clone, Debug)]
pub(crate) struct Snapshot {
    /// The tree of the working copy as jj last recorded it, which the snapshot starts from.
    pub(crate) base: MergedTree,

    /// The stamp of jj's state of the working copy when the snapshot read it.
    pub(crate) stamp: TreeStateStamp,

    /// The tree of the files in the working copy.
    pub(crate) tree: MergedTree,

    pub(crate) taken_at: ZonedDateTime,

    /// The paths whose files differ between `base` and `tree`. The next snapshot starts from jj's state again, so it
    /// must examine them again, even when they didn't change since.
    dirty: BTreeSet<RepoPathBuf>,
}

impl Snapshot {
    /// Returns whether a snapshot after this one would find nothing new, because every path in `paths` is ignored and
    /// untracked, as the files that a build writes in its output directory are.
    pub(crate) async fn ignores(
        &self,
        workspace: &Workspace,
        paths: &BTreeSet<RepoPath>,
    ) -> Result<bool, SnapshotError> {
        let base_ignores = &workspace.snapshot_settings().config.base_ignores;
        let mut directories: HashMap<RepoPathBuf, Arc<GitIgnoreFile>> = HashMap::new();

        for path in paths {
            let path = convert::jj_repo_path(path);

            // A changed `.gitignore` file may stop ignoring others.
            let is_git_ignore = path
                .components()
                .next_back()
                .is_some_and(|name| name.as_internal_str() == ".gitignore");
            if is_git_ignore {
                return Ok(false);
            }

            let tracked = self.dirty.contains(path) || !self.base.path_value(path).await?.is_absent();
            if tracked {
                return Ok(false);
            }

            // The patterns of the `.gitignore` files of the path's ancestors apply to it, and an ignored ancestor
            // directory ignores everything in it.
            let mut ignores = base_ignores.clone();
            let mut directory = RepoPathBuf::root();
            let mut ignored = false;

            for component in path.components() {
                ignores = match directories.get(&directory) {
                    Some(ignores) => ignores.clone(),

                    // jj only reads a `.gitignore` that is a regular file, not a symlink.
                    None => {
                        let file = directory.to_fs_path_unchecked(workspace.root()).join(".gitignore");
                        let chained = if file.symlink_metadata().is_ok_and(|metadata| metadata.is_file()) {
                            ignores.chain_with_file(&directory, file)?
                        } else {
                            ignores
                        };
                        directories.insert(directory.clone(), chained.clone());

                        chained
                    }
                };

                // jj takes a symlink to a directory for a file.
                let child = directory.join(component);
                let is_directory = *child != *path
                    || child
                        .to_fs_path_unchecked(workspace.root())
                        .symlink_metadata()
                        .is_ok_and(|metadata| metadata.is_dir());
                if is_directory && ignores.matches_dir(&child) || !is_directory && ignores.matches_file(&child) {
                    ignored = true;
                    break;
                }

                directory = child;
            }

            if !ignored {
                return Ok(false);
            }
        }

        Ok(true)
    }

    /// Returns the paths, relative to the workspace root, that a snapshot after this one must examine:
    ///
    /// - `paths`, which changed since this snapshot;
    /// - `changed_in_jj`, at which jj's state changed since this snapshot;
    /// - the paths that this snapshot found different from jj's state.
    ///
    /// The monitor that `FsmonitorSettings::Test` stands for reports files, and a snapshot only examines the reported
    /// files. A watcher may report a directory instead, for example one that was moved into the workspace, so each of
    /// `paths` also comes with a `.gitignore` file in it, which needn't exist: a snapshot rescans the directory of each
    /// reported `.gitignore` file, because a changed `.gitignore` file may ignore other files.
    fn paths_to_examine<'a>(
        &'a self,
        paths: &'a BTreeSet<RepoPath>,
        changed_in_jj: &'a [RepoPathBuf],
    ) -> impl Iterator<Item = PathBuf> + 'a {
        let from_jj_state = self
            .dirty
            .iter()
            .chain(changed_in_jj)
            .map(|path| PathBuf::from(path.as_internal_file_string()));

        let changed = paths.iter().flat_map(|path| {
            let path = PathBuf::from(path.as_ref());
            let git_ignore = path.join(".gitignore");

            [path, git_ignore]
        });

        from_jj_state.chain(changed)
    }
}

/// The size, the modification time and the inode of `.jj/working_copy/tree_state`. jj replaces the file whenever it
/// records a new state of the working copy, so a new state has a new file, with a new inode even when the file system
/// keeps coarse modification times.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TreeStateStamp {
    len: u64,
    modified: SystemTime,
    inode: u64,
}

impl TreeStateStamp {
    /// Returns the stamp of `.jj/working_copy/tree_state` in `workspace`, or `None` if the file doesn't exist.
    pub(crate) fn read(workspace: &Workspace) -> Result<Option<Self>, SnapshotError> {
        match fs::metadata(workspace.state_path().join("tree_state")) {
            Ok(metadata) => {
                #[cfg(unix)]
                let inode = std::os::unix::fs::MetadataExt::ino(&metadata);
                #[cfg(not(unix))]
                let inode = 0;

                Ok(Some(Self {
                    len: metadata.len(),
                    modified: metadata.modified().map_err(SnapshotError::ReadTreeState)?,
                    inode,
                }))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(SnapshotError::ReadTreeState(error)),
        }
    }
}

impl Workspace {
    /// Snapshots the files in the working copy, without the working-copy lock and without changing jj's state of the
    /// working copy.
    ///
    /// The snapshot starts from jj's state. It examines all files if `previous` is `None` or `paths` is
    /// [`ChangedPaths::Unknown`]. Otherwise it examines `paths`, and also the paths that `previous` found different
    /// from jj's state and those at which jj's state changed since `previous`. So its cost grows with the number of
    /// files that differ from jj's state, until a `jj` command records a new state: about 20 ms with 1,000 such files,
    /// and 150 to 230 ms with 10,000.
    ///
    /// Returns the snapshot, and the paths whose files differ from `previous` if `previous` started from the same state
    /// of jj. It blocks the calling thread for as long as reading the files takes.
    pub(crate) async fn snapshot(
        &self,
        previous: Option<&Snapshot>,
        paths: &ChangedPaths,
    ) -> Result<(Snapshot, Option<Vec<RepoPathBuf>>), SnapshotError> {
        /// The threads that examine the files of the working copy, apart from rayon's global pool, which the app's
        /// diffs use.
        ///
        /// On a machine with 14 cores, a snapshot of 50,000 files took 1.2 s on 2 threads, 0.81 s on 4, 0.62 s on 7,
        /// 0.58 s on 8 and 0.63 s on 14. So a snapshot uses half the cores, at least 4 and at most 8, and leaves the
        /// others to the app.
        static SNAPSHOT_THREADS: LazyLock<rayon::ThreadPool> = LazyLock::new(|| {
            let threads = thread::available_parallelism()
                .map_or(4, |threads| threads.get() / 2)
                .clamp(4, 8);

            rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .thread_name(|index| format!("jujuba-snapshot-{index}"))
                .build()
                .expect("the snapshot threads can be started")
        });

        let settings = self.snapshot_settings();
        let state_path = self.state_path();

        // `TreeState::load` writes an empty state when there is none. jj writes the state when it creates the
        // workspace, so it is only missing while jj creates a workspace, or after something deleted it.
        let stamp =
            TreeStateStamp::read(self)?.ok_or_else(|| SnapshotError::NoTreeState(state_path.join("tree_state")))?;

        let previous_paths = previous.zip(match paths {
            ChangedPaths::Paths(paths) => Some(paths),
            ChangedPaths::Unknown => None,
        });

        // jj-lib limits a snapshot to some files only through a filesystem monitor, and `FsmonitorSettings::Test`
        // stands for a monitor that reports the given files. Both arms replace the user's `fsmonitor.backend`, because
        // jujuba's jj-lib is built without Watchman.
        let fsmonitor_settings = |changed_in_jj: &[RepoPathBuf]| match previous_paths {
            Some((previous, paths)) => FsmonitorSettings::Test {
                changed_files: previous.paths_to_examine(paths, changed_in_jj).collect(),
            },
            None => FsmonitorSettings::None,
        };

        // jj writes the state to a temporary file and renames it, so this reads a complete state even while jj writes a
        // new one. The snapshot only changes the state in memory, and drops it.
        let load = |fsmonitor_settings| {
            let mut tree_state_settings = settings.tree_state.clone();
            tree_state_settings.fsmonitor_settings = fsmonitor_settings;

            TreeState::load(
                self.store().clone(),
                self.root().to_owned(),
                state_path.to_owned(),
                &tree_state_settings,
            )
        };

        let mut tree_state = load(fsmonitor_settings(&[]))?;
        let base = tree_state.current_tree().clone();

        // jj may have recorded a file with content that the file no longer has: the agent wrote the file again after jj
        // read it, and the watcher reported that write before it reported jj's new state. So the paths at which jj's
        // state changed need examining too.
        if let Some((previous, _)) = previous_paths
            && previous.base.tree_ids() != base.tree_ids()
        {
            let changed_in_jj: Vec<_> = previous
                .base
                .diff(&base, &EverythingMatcher)
                .map(|entry| entry.path)
                .collect()
                .await;
            tree_state = load(fsmonitor_settings(&changed_in_jj))?;
        }

        let taken_at = ZonedDateTime::now();

        // The snapshot runs on one of the snapshot threads, so that the jobs that it spawns go to them too. A thread of
        // rayon that waits for its jobs runs other jobs meanwhile, which may be another snapshot, so the snapshot runs
        // on pollster, which doesn't refuse to run inside another executor.
        SNAPSHOT_THREADS.install(|| pollster::block_on(tree_state.snapshot(&settings.config.snapshot_options())))?;
        let tree = tree_state.current_tree().clone();

        // The paths that changed since `previous` update its dirty paths, which is faster than a diff from `base` when
        // many files differ from jj's state.
        let (dirty, changed) = match previous {
            Some(previous) if previous.base.tree_ids() == base.tree_ids() => {
                let changed: Vec<_> = previous
                    .tree
                    .diff(&tree, &EverythingMatcher)
                    .map(|entry| entry.path)
                    .collect()
                    .await;
                let mut dirty = previous.dirty.clone();

                for path in &changed {
                    if tree.path_value(path).await? == base.path_value(path).await? {
                        dirty.remove(path);
                    } else {
                        dirty.insert(path.clone());
                    }
                }

                (dirty, Some(changed))
            }

            _ => {
                let dirty = base
                    .diff(&tree, &EverythingMatcher)
                    .map(|entry| entry.path)
                    .collect()
                    .await;

                (dirty, None)
            }
        };

        Ok((
            Snapshot {
                base,
                stamp,
                tree,
                taken_at,
                dirty,
            },
            changed,
        ))
    }
}
