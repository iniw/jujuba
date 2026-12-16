use derive_more::AsRef;
use itertools::Itertools as _;
use jj_lib::{
    backend::{
        self, BackendError, CopyId, FileId, MergedTreeValue, MergedTreeValueExt as _, SymlinkId, TreeId, TreeValue,
    },
    conflict_labels::ConflictLabels,
    conflicts::{
        ConflictMarkerStyle, ConflictMaterializeOptions, materialize_merge_result_to_bytes,
        try_materialize_file_conflict_value,
    },
    files::{FileMergeHunkLevel, MergeOptions},
    git,
    merge::{Merge, SameChange},
    object_id::ObjectId as _,
};
use jujuba_model::RepoPath;
use serde::{Deserialize, Serialize};

use crate::{Workspace, convert, workspace::on_blocking_thread};

#[cfg(test)]
mod tests;

/// A version of a file, identified by its content, which [`Workspace::read`] reads.
///
/// Two versions are equal when they have the same content, so a version can key a cache of contents.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FileVersion(Version);

impl FileVersion {
    /// Returns the version of a file that `value` holds in a tree with `labels`, or `None` if `value` is absent or a
    /// directory. A conflict reads with `options`.
    ///
    /// A conflicted tree holds each of its conflicted paths with as many terms as the tree has, so the terms are
    /// simplified first, together with their labels: a version is the same file as in another tree when only the
    /// number of terms differs. A value with another number of terms than `labels`, such as one that a diff already
    /// simplified, has no labels.
    pub(crate) fn new(
        value: MergedTreeValue,
        labels: &ConflictLabels,
        options: &ConflictMaterializeOptions,
    ) -> Option<Self> {
        let (labels, value) = if labels.as_merge().iter().len() == value.iter().len() {
            labels.simplify_with(&value)
        } else {
            (ConflictLabels::unlabeled(), value.simplify())
        };
        let version = match value.into_resolved() {
            Ok(None | Some(TreeValue::Tree(_))) => return None,
            Ok(Some(TreeValue::File { id, executable, .. })) => Version::File { id, executable },
            Ok(Some(TreeValue::Symlink(id))) => Version::Symlink(id),
            Ok(Some(TreeValue::GitSubmodule(id))) => Version::Submodule(id),
            Err(terms) => Version::Conflict(Box::new(Conflict {
                terms: terms.map(|term| {
                    term.as_ref().map(|term| match term {
                        TreeValue::File { id, executable, .. } => TreeValue::File {
                            id: id.clone(),
                            executable: *executable,
                            copy_id: CopyId::placeholder(),
                        },
                        term => term.clone(),
                    })
                }),
                labels,
                options: MaterializeOptions::from(options),
            })),
        };

        Some(Self(version))
    }

    pub fn kind(&self) -> FileKind {
        match &self.0 {
            &Version::File { executable, .. } => FileKind::File { executable },
            Version::Symlink(_) => FileKind::Symlink,
            Version::Submodule(_) => FileKind::Submodule,
            Version::Conflict(_) => FileKind::Conflict,
        }
    }

    pub fn content_id(&self) -> ContentId {
        let stored = match &self.0 {
            Version::File { id, executable } => StoredVersion::File {
                id: id.to_bytes(),
                executable: *executable,
            },
            Version::Symlink(id) => StoredVersion::Symlink { id: id.to_bytes() },
            Version::Submodule(id) => StoredVersion::Submodule { commit: id.to_bytes() },

            Version::Conflict(conflict) => StoredVersion::Conflict {
                terms: conflict
                    .terms
                    .iter()
                    .map(|term| {
                        term.as_ref().map(|term| match term {
                            TreeValue::File { id, executable, .. } => StoredTerm::File {
                                id: id.to_bytes(),
                                executable: *executable,
                            },
                            TreeValue::Symlink(id) => StoredTerm::Symlink { id: id.to_bytes() },
                            TreeValue::GitSubmodule(id) => StoredTerm::Submodule { commit: id.to_bytes() },
                            TreeValue::Tree(id) => StoredTerm::Tree { id: id.to_bytes() },
                        })
                    })
                    .collect(),
                labels: if conflict.labels.has_labels() {
                    conflict.labels.as_merge().iter().cloned().collect()
                } else {
                    Vec::new()
                },
                options: conflict.options,
            },
        };

        ContentId(
            postcard::to_allocvec(&stored)
                .expect("a stored version always serializes")
                .into(),
        )
    }
}

/// What a version of a file is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileKind {
    File {
        executable: bool,
    },
    Symlink,
    Submodule,

    /// A conflict between versions of the file, which [`Workspace::read`] materializes with conflict markers.
    Conflict,
}

/// The ID of a version's content, which the app can store and read back with [`Workspace::read_content`] after no
/// stack holds the version anymore.
///
/// The same version always gives the same bytes, in every version of jujuba. The bytes hold the version's kind and
/// object IDs, and for a conflict its terms, their labels and the options that decide how it reads, so that the ID of
/// a conflict changes when the options do.
#[derive(Clone, Debug, PartialEq, Eq, Hash, AsRef)]
#[as_ref([u8])]
pub struct ContentId(Box<[u8]>);

impl ContentId {
    /// Returns `bytes` as a content ID, if they are one, as those that [`FileVersion::content_id`] returns are.
    pub fn from_bytes(bytes: impl Into<Box<[u8]>>) -> Result<Self, InvalidContentId> {
        let id = Self(bytes.into());

        match id.decode() {
            Some(_) => Ok(id),
            None => Err(InvalidContentId),
        }
    }

    /// Returns the version that the ID names, or `None` if the bytes aren't the ID of a version.
    fn decode(&self) -> Option<FileVersion> {
        let version = match postcard::from_bytes(&self.0).ok()? {
            StoredVersion::File { id, executable } => Version::File {
                id: FileId::new(id),
                executable,
            },
            StoredVersion::Symlink { id } => Version::Symlink(SymlinkId::new(id)),
            StoredVersion::Submodule { commit } => Version::Submodule(backend::CommitId::new(commit)),

            StoredVersion::Conflict { terms, labels, options } => {
                // A conflict has a first side and at least one base and side after it, and at least one of its terms
                // is a file, a symlink or a submodule.
                let has_content = terms.iter().any(|term| {
                    matches!(
                        term,
                        Some(StoredTerm::File { .. } | StoredTerm::Symlink { .. } | StoredTerm::Submodule { .. })
                    )
                });
                if terms.len() < 3 || terms.len() % 2 == 0 || !has_content {
                    return None;
                }
                if !(labels.is_empty() || labels.len() == terms.len()) {
                    return None;
                }

                let terms = terms.into_iter().map(|term| {
                    term.map(|term| match term {
                        StoredTerm::File { id, executable } => TreeValue::File {
                            id: FileId::new(id),
                            executable,
                            copy_id: CopyId::placeholder(),
                        },
                        StoredTerm::Symlink { id } => TreeValue::Symlink(SymlinkId::new(id)),
                        StoredTerm::Submodule { commit } => TreeValue::GitSubmodule(backend::CommitId::new(commit)),
                        StoredTerm::Tree { id } => TreeValue::Tree(TreeId::new(id)),
                    })
                });

                Version::Conflict(Box::new(Conflict {
                    terms: Merge::from_vec(terms.collect_vec()),
                    labels: ConflictLabels::from_vec(labels),
                    options,
                }))
            }
        };

        Some(FileVersion(version))
    }
}

/// Bytes that aren't the ID of a file version.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("The bytes aren't the content ID of a file version")]
pub struct InvalidContentId;

impl Workspace {
    /// Reads the content of `version`, the version of the file at `path` that a [`ChangedFile`](crate::ChangedFile)
    /// holds: the bytes of a file, a conflict materialized with conflict markers, the target of a symlink, or the
    /// commit ID of a Git submodule in hex. It reads nothing when the version holds more than `limit` bytes.
    ///
    /// A version is identified by its content, so the read gives the same result whenever it runs, even after the
    /// stack that it came from has changed.
    ///
    /// Each read runs on one of tokio's threads for blocking work, and nothing limits how many reads run at once, so
    /// the app should bound the reads that it starts in parallel.
    pub async fn read(&self, path: &RepoPath, version: &FileVersion, limit: u64) -> Result<Contents, ReadError> {
        let workspace = self.clone();
        let path = path.clone();
        let version = version.clone();

        on_blocking_thread(move || async move { workspace.read_on_this_thread(&path, &version, limit).await }).await
    }

    /// Reads the content that `id` names, as [`read`](Self::read) reads the version that it came from. Fails with
    /// [`ReadError::NotFound`] if the repository doesn't have the content anymore.
    pub async fn read_content(&self, path: &RepoPath, id: &ContentId, limit: u64) -> Result<Contents, ReadError> {
        let version = id
            .decode()
            .expect("`ContentId::from_bytes` checks that the bytes decode");

        self.read(path, &version, limit).await
    }

    /// Reads `version`, as [`read`](Self::read) does, on the calling thread, which it blocks while it reads.
    ///
    /// It reads a file or a symlink through a gix handle of this thread, in one buffer of the right size. jj-lib's Git
    /// backend reads every object through one handle behind a mutex, so the reads of several threads would wait for
    /// each other, and it copies a file twice.
    async fn read_on_this_thread(
        &self,
        path: &RepoPath,
        version: &FileVersion,
        limit: u64,
    ) -> Result<Contents, ReadError> {
        let path = convert::jj_repo_path(path);
        let backend = git::get_git_backend(self.store()).expect("`Workspace::open` only opens Git repositories");
        let git_repo = backend.git_repo();

        let bytes = match &version.0 {
            Version::File { id, .. } => return read_blob(&git_repo, id.as_bytes(), limit),
            Version::Symlink(id) => return read_blob(&git_repo, id.as_bytes(), limit),
            Version::Submodule(id) => id.hex().into_bytes(),

            Version::Conflict(conflict) => {
                let size = conflict_size(&git_repo, &conflict.terms)?;
                if size > limit {
                    return Ok(Contents::TooLarge { size });
                }

                let not_found = |error| match error {
                    BackendError::ObjectNotFound { .. } => ReadError::NotFound,
                    error => ReadError::Backend(error),
                };

                match try_materialize_file_conflict_value(self.store(), path, &conflict.terms, &conflict.labels)
                    .await
                    .map_err(not_found)?
                {
                    Some(file) => {
                        let options = ConflictMaterializeOptions::from(conflict.options);
                        let mut bytes: Vec<u8> =
                            materialize_merge_result_to_bytes(&file.contents, &file.labels, &options).into();

                        // The buffer grew by doubling, and the app may keep it in a cache.
                        bytes.shrink_to_fit();

                        bytes
                    }

                    // A conflict with a symlink, a submodule or a directory reads as jj describes it.
                    None => conflict.terms.describe(&conflict.labels).into_bytes(),
                }
            }
        };

        let size = bytes.len() as u64;
        if size > limit {
            return Ok(Contents::TooLarge { size });
        }

        Ok(Contents::Bytes(bytes))
    }
}

/// The content of a file version, unless it is larger than the limit of the read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Contents {
    Bytes(Vec<u8>),

    /// The version holds `size` bytes, more than the limit. For a conflict, it is the size of all its terms, or, if
    /// only the conflict with its markers is larger than the limit, the size of that.
    TooLarge {
        size: u64,
    },
}

/// An error that prevented reading a file version.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    /// The content ID's object IDs aren't of the kind of hash that the repository uses, so it comes from another
    /// repository.
    #[error("The content ID is of another kind of hash than the repository")]
    OtherHashKind,

    /// The repository doesn't have the content, for example because `jj util gc` deleted it after no commit held it
    /// anymore.
    #[error("The content isn't in the repository")]
    NotFound,

    #[error("Failed to read the file")]
    Backend(#[source] BackendError),
}

/// What a [`FileVersion`] holds.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Version {
    File { id: FileId, executable: bool },
    Symlink(SymlinkId),
    Submodule(backend::CommitId),
    Conflict(Box<Conflict>),
}

/// A conflict between versions of a file, with what decides how a read materializes it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Conflict {
    /// The terms, with the copy IDs of their files left out, because they aren't part of the content.
    terms: MergedTreeValue,

    /// The labels of the sides, which the conflict markers show.
    labels: ConflictLabels,

    options: MaterializeOptions,
}

/// The options of jj that change how a conflict reads: the style of its markers, and how its hunks merge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct MaterializeOptions {
    marker_style: MarkerStyle,
    hunk_level: HunkLevel,
    same_change: SameChangeRule,
}

impl From<&ConflictMaterializeOptions> for MaterializeOptions {
    fn from(options: &ConflictMaterializeOptions) -> Self {
        Self {
            marker_style: match options.marker_style {
                ConflictMarkerStyle::Diff => MarkerStyle::Diff,
                ConflictMarkerStyle::DiffExperimental => MarkerStyle::DiffExperimental,
                ConflictMarkerStyle::Snapshot => MarkerStyle::Snapshot,
                ConflictMarkerStyle::Git => MarkerStyle::Git,
            },
            hunk_level: match options.merge.hunk_level {
                FileMergeHunkLevel::Line => HunkLevel::Line,
                FileMergeHunkLevel::Word => HunkLevel::Word,
            },
            same_change: match options.merge.same_change {
                SameChange::Keep => SameChangeRule::Keep,
                SameChange::Accept => SameChangeRule::Accept,
            },
        }
    }
}

impl From<MaterializeOptions> for ConflictMaterializeOptions {
    fn from(options: MaterializeOptions) -> Self {
        Self {
            marker_style: match options.marker_style {
                MarkerStyle::Diff => ConflictMarkerStyle::Diff,
                MarkerStyle::DiffExperimental => ConflictMarkerStyle::DiffExperimental,
                MarkerStyle::Snapshot => ConflictMarkerStyle::Snapshot,
                MarkerStyle::Git => ConflictMarkerStyle::Git,
            },
            marker_len: None,
            merge: MergeOptions {
                hunk_level: match options.hunk_level {
                    HunkLevel::Line => FileMergeHunkLevel::Line,
                    HunkLevel::Word => FileMergeHunkLevel::Word,
                },
                same_change: match options.same_change {
                    SameChangeRule::Keep => SameChange::Keep,
                    SameChangeRule::Accept => SameChange::Accept,
                },
            },
        }
    }
}

/// A version of a file as a [`ContentId`] encodes it with postcard. The object IDs are those of the Git store.
///
/// postcard encodes the variants of an enum by their index and the fields of a struct and of a variant in their order.
/// So that the same version always gives the same ID, this enum, [`StoredTerm`], [`MarkerStyle`], [`HunkLevel`] and
/// [`SameChangeRule`] must only add variants at the end, and their variants and [`MaterializeOptions`] must keep
/// their fields.
#[derive(Serialize, Deserialize)]
enum StoredVersion {
    File {
        id: Vec<u8>,
        executable: bool,
    },
    Symlink {
        id: Vec<u8>,
    },
    Submodule {
        commit: Vec<u8>,
    },

    Conflict {
        /// The terms of the conflict in jj's order: the first side, then each base followed by the next side.
        terms: Vec<Option<StoredTerm>>,

        /// The labels of the terms, in the same order, or none if the conflict has no labels.
        labels: Vec<String>,

        options: MaterializeOptions,
    },
}

/// A term of a conflict as a [`StoredVersion`] stores it.
#[derive(Serialize, Deserialize)]
enum StoredTerm {
    File { id: Vec<u8>, executable: bool },
    Symlink { id: Vec<u8> },
    Submodule { commit: Vec<u8> },
    Tree { id: Vec<u8> },
}

/// jj's styles of conflict markers. A [`ContentId`] encodes the index of a variant, so jujuba defines its own enum,
/// which doesn't change when jj reorders its variants.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
enum MarkerStyle {
    Diff,
    DiffExperimental,
    Snapshot,
    Git,
}

/// jj's granularities of the hunks of a merge, in jujuba's own enum, as [`MarkerStyle`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
enum HunkLevel {
    Line,
    Word,
}

/// Whether jj resolves a conflict whose sides make the same change, in jujuba's own enum, as [`MarkerStyle`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
enum SameChangeRule {
    Keep,
    Accept,
}

/// Reads the blob with `id` from the Git store, unless it holds more than `limit` bytes.
fn read_blob(git_repo: &gix::Repository, id: &[u8], limit: u64) -> Result<Contents, ReadError> {
    let size = blob_size(git_repo, id)?;
    if size > limit {
        return Ok(Contents::TooLarge { size });
    }

    let id = object_id(git_repo, id)?;
    let mut object = git_repo
        .try_find_object(id)
        .map_err(|error| ReadError::Backend(BackendError::Other(error.into())))?
        .ok_or(ReadError::NotFound)?;

    Ok(Contents::Bytes(std::mem::take(&mut object.data)))
}

/// Returns the number of bytes that the files and symlinks of the conflict `terms` hold, as the Git store records
/// them, without reading their contents.
fn conflict_size(git_repo: &gix::Repository, terms: &MergedTreeValue) -> Result<u64, ReadError> {
    let mut size = 0;
    for term in terms.iter().flatten() {
        let id = match term {
            TreeValue::File { id, .. } => id.as_bytes(),
            TreeValue::Symlink(id) => id.as_bytes(),
            TreeValue::GitSubmodule(_) | TreeValue::Tree(_) => continue,
        };
        size += blob_size(git_repo, id)?;
    }

    Ok(size)
}

/// Returns the size of the blob with `id` in the Git store, without reading it.
fn blob_size(git_repo: &gix::Repository, id: &[u8]) -> Result<u64, ReadError> {
    let id = object_id(git_repo, id)?;
    let header = git_repo
        .try_find_header(id)
        .map_err(|error| ReadError::Backend(BackendError::Other(error.into())))?
        .ok_or(ReadError::NotFound)?;

    Ok(header.size())
}

/// Returns the Git object ID with the bytes `id`, which must be a hash of the kind that `git_repo` uses.
fn object_id(git_repo: &gix::Repository, id: &[u8]) -> Result<gix::ObjectId, ReadError> {
    match gix::ObjectId::try_from(id) {
        Ok(id) if id.kind() == git_repo.object_hash() => Ok(id),
        _ => Err(ReadError::OtherHashKind),
    }
}
