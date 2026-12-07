//! Conversions of jj's change IDs, commit IDs and paths into those of `model`, and back. They can't fail, because
//! `model` checks the rules that jj's values already follow.

use jj_lib::{backend, object_id::ObjectId as _, repo_path::RepoPath as JjRepoPath};
use model::{ChangeId, CommitId, RepoPath};

/// Returns the ID of a change that jj read from the repository.
///
/// jujuba only opens repositories that jj stores in Git, and jj's Git backend gives every change an ID of 16 bytes,
/// which is what [`ChangeId`] requires.
pub(crate) fn change_id(id: &backend::ChangeId) -> ChangeId {
    ChangeId::new(id.reverse_hex()).expect("jj's Git backend makes change IDs of 16 bytes")
}

/// Returns the ID of a commit that jj read from the repository, whose Git backend gives every commit an ID of 20 bytes.
pub(crate) fn commit_id(id: &backend::CommitId) -> CommitId {
    CommitId::new(id.hex()).expect("jj's Git backend makes commit IDs of 20 bytes")
}

/// Returns jj's ID of the commit `id`.
pub(crate) fn jj_commit_id(id: &CommitId) -> backend::CommitId {
    backend::CommitId::try_from_hex(id.as_ref()).expect("a commit ID is hexadecimal")
}

/// Returns the path of a file in a tree of jj.
///
/// [`RepoPath`] follows the rules of jj's own paths, and the path of a file is never the root, which is the one path
/// of jj that it rejects.
pub(crate) fn repo_path(path: &JjRepoPath) -> RepoPath {
    RepoPath::new(path.as_internal_file_string()).expect("jj's path of a file is a valid path")
}

/// Returns `path` as jj's path of the file, which never fails, because every [`RepoPath`] follows jj's rules.
pub(crate) fn jj_repo_path(path: &RepoPath) -> &JjRepoPath {
    JjRepoPath::from_internal_string(path.as_ref()).expect("jj accepts every valid path")
}
