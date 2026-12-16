//! The copies and renames of files between two trees, as jj finds them: from the copy records of its backend, which
//! the Git backend computes with gix's tracking of rewrites.

use std::sync::Arc;

use futures::TryStreamExt as _;
use jj_lib::{
    backend::{self, BackendError, CopyRecord, FileId, TreeId},
    copies::CopyRecords,
    git,
    merge::Merge,
    merged_tree::MergedTree,
    object_id::ObjectId as _,
    repo_path::RepoPathBuf,
    store::Store,
};
use jujuba_model::RepoPath;

use crate::workspace::on_blocking_thread;

/// Where a file that a commit copies or renames comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopySource {
    /// The path of the file before the change.
    pub path: RepoPath,

    pub kind: CopyKind,
}

/// Whether a file's source still exists after the change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyKind {
    /// The source path no longer holds the file.
    Rename,

    /// The source path still holds the file.
    Copy,
}

/// The tracking of the copies and renames in a snapshot of the working-copy commit, from the tree of the commit's
/// parents to the snapshot's tree, which a [`LiveStack`](crate::LiveStack) leaves for later, so that a new stack
/// doesn't wait for it: gix's tracking of rewrites takes up to a second on a working copy that adds thousands of files.
#[derive(Clone, Debug)]
pub struct CopyTracking {
    store: Arc<Store>,
    from: (MergedTree, backend::CommitId),
    to: (MergedTree, backend::CommitId),
}

impl CopyTracking {
    /// The tracking of the copies from `from`, the tree of the commit with the ID that goes with it, to `to`, which
    /// no commit has yet, as [`tree_copies`] describes.
    pub(crate) fn new(
        store: Arc<Store>,
        from: (MergedTree, backend::CommitId),
        to: (MergedTree, backend::CommitId),
    ) -> Self {
        Self { store, from, to }
    }

    /// Tracks the copies and renames, on a thread for blocking work.
    pub async fn run(self) -> Result<TrackedCopies, BackendError> {
        on_blocking_thread(move || async move {
            let records = tree_copies(&self.store, &self.from.0, &self.from.1, &self.to.0, &self.to.1)?;

            Ok(TrackedCopies {
                trees: (self.from.0.tree_ids().clone(), self.to.0.tree_ids().clone()),
                records: records.into(),
            })
        })
        .await
    }
}

/// The copies and renames that a [`CopyTracking`] found.
#[derive(Clone, Debug)]
pub struct TrackedCopies {
    /// The trees that the tracking compared: the tree of the commit's parents, and the snapshot's tree.
    pub(crate) trees: (Merge<TreeId>, Merge<TreeId>),

    pub(crate) records: Arc<[CopyRecord]>,
}

/// The copies and renames from each of the commits `roots` to each of the commits `heads`, as `jj diff` gets them for
/// a commit and its parents.
pub(crate) async fn commit_copies(
    store: &Store,
    roots: &[backend::CommitId],
    heads: &[backend::CommitId],
) -> Result<CopyRecords, BackendError> {
    let mut copies = CopyRecords::default();
    copies.add_records(commit_copy_records(store, roots, heads).await?);

    Ok(copies)
}

/// The records of the copies and renames from each of the commits `roots` to each of the commits `heads`.
pub(crate) async fn commit_copy_records(
    store: &Store,
    roots: &[backend::CommitId],
    heads: &[backend::CommitId],
) -> Result<Vec<CopyRecord>, BackendError> {
    let mut records = Vec::new();
    for head in heads {
        for root in roots {
            let mut found = store.get_copy_records(None, root, head)?;
            while let Some(record) = found.try_next().await? {
                records.push(record);
            }
        }
    }

    Ok(records)
}

/// The records of the copies and renames from the tree `from`, of the commit `from_commit`, to the tree `to`, which
/// may be one that no commit has yet, such as a snapshot of the working copy that jj hasn't recorded. `to_commit` is
/// the commit that has `to`, or the one that `to` will become, such as the recorded working-copy commit.
///
/// jj's backend only finds the copies between two commits, so this runs the same tracking of rewrites as its Git
/// backend, with the same options, on the trees. The first term of a conflicted tree stands for the tree, as it does
/// for the backend.
pub(crate) fn tree_copies(
    store: &Store,
    from: &MergedTree,
    from_commit: &backend::CommitId,
    to: &MergedTree,
    to_commit: &backend::CommitId,
) -> Result<Vec<CopyRecord>, BackendError> {
    let other = |error: Box<dyn std::error::Error + Send + Sync>| BackendError::Other(error);
    let git_repo = git::get_git_repo(store).map_err(|error| other(error.into()))?;
    let tree = |tree: &MergedTree| -> Result<gix::Tree<'_>, BackendError> {
        let id = gix::ObjectId::try_from(tree.tree_ids().first().as_bytes()).map_err(|error| other(error.into()))?;

        git_repo.find_tree(id).map_err(|error| other(error.into()))
    };
    let (from_tree, to_tree) = (tree(from)?, tree(to)?);

    let mut records = Vec::new();
    let mut error = None;
    from_tree
        .changes()
        .map_err(|error| other(error.into()))?
        .options(|options| {
            options.track_path().track_rewrites(Some(gix::diff::Rewrites {
                copies: Some(gix::diff::rewrites::Copies {
                    source: gix::diff::rewrites::CopySource::FromSetOfModifiedFiles,
                    percentage: Some(0.5),
                }),
                percentage: Some(0.5),
                limit: 1000,
                track_empty: false,
            }));
        })
        .for_each_to_obtain_tree(&to_tree, |change| {
            if let gix::object::tree::diff::Change::Rewrite {
                source_location,
                source_entry_mode,
                source_id,
                entry_mode,
                location,
                ..
            } = change
                && source_entry_mode.is_blob()
                && entry_mode.is_blob()
            {
                let path = |location: &[u8]| {
                    str::from_utf8(location)
                        .ok()
                        .and_then(|location| RepoPathBuf::from_internal_string(location).ok())
                };

                match (path(source_location), path(location)) {
                    (Some(source), Some(target)) => records.push(CopyRecord {
                        target,
                        target_commit: to_commit.clone(),
                        source,
                        source_file: FileId::from_bytes(source_id.as_bytes()),
                        source_commit: from_commit.clone(),
                    }),
                    _ => error = Some(other(InvalidCopyPath.into())),
                }
            }

            Ok(gix::object::tree::diff::Action::Continue(()))
        })
        .map_err(|error| other(error.into()))?;

    match error {
        Some(error) => Err(error),
        None => Ok(records),
    }
}

/// A path of a copy or a rename that jj can't take as the path of a file, because it isn't valid UTF-8 or isn't a valid
/// path in a repository.
#[derive(Debug, thiserror::Error)]
#[error("A copied or renamed path isn't a valid path in the repository")]
struct InvalidCopyPath;
