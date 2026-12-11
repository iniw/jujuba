use std::{
    collections::HashMap,
    future, slice,
    sync::{Arc, Mutex},
};

use futures::{StreamExt as _, TryStreamExt as _, stream::FuturesUnordered};
use itertools::Itertools as _;
use jiff::ZonedDateTime;
use jj_lib::{
    backend::{self, BackendError, TreeId},
    conflict_labels::ConflictLabels,
    copies::CopyRecords,
    evolution::{CommitEvolutionEntry, WalkPredecessorsError, walk_predecessors},
    merge::Merge,
    merged_tree::MergedTree,
    object_id::ObjectId as _,
    repo::Repo as _,
    repo_path::RepoPathBuf,
    rewrite::rebase_to_dest_parent,
};

use crate::{
    ChangedFile, Commit, CommitId, Stack, WorkingCopyFiles,
    convert::commit_id,
    copies::{commit_copies, tree_copies},
    stack::changed_files,
    workspace::on_blocking_thread,
};

#[cfg(test)]
mod tests;

impl Stack {
    /// Returns up to `limit` evolution entries of the change of the commit at `index` in [`commits`](Self::commits),
    /// newest first, as `jj evolog` lists them. For the working-copy commit, jujuba's snapshot is the newest entry
    /// when it differs from the commit that jj recorded last.
    ///
    /// jj finds the evolution entries by walking back through the operations until the one that created the oldest
    /// entry that this returns, so the walk takes longer for older entries, and `limit` stops it early. The stacks that
    /// load after this one keep the entries that it found for the commits that they still hold.
    ///
    /// # Panics
    ///
    /// If `index` is outside the stack.
    pub async fn evolution(&self, index: usize, limit: usize) -> Result<Vec<EvolutionEntry>, EvolutionError> {
        let commit = &self.commits()[index];
        let recorded = commit.recorded().clone();

        let snapshot = match self.working_copy() {
            Some(working_copy) if working_copy.index == index && !commit.shows_recorded_files() => {
                let WorkingCopyFiles::Snapshot { taken_at } = &working_copy.files else {
                    unreachable!("the working-copy commit only shows other files than jj's in a snapshot");
                };

                Some(EvolutionEntry {
                    commit_id: commit_id(recorded.id()),
                    timestamp: Some(taken_at.clone()),
                    origin: Origin::Snapshot,
                    description: recorded.description().to_owned(),
                    id: EntryId::Snapshot,
                    source: Source::Snapshot {
                        recorded: recorded.clone(),
                        tree: commit.tree().clone(),
                    },
                })
            }

            _ => None,
        };

        let limit_of_recorded = limit.saturating_sub(usize::from(snapshot.is_some()));
        let cache = commit.evolution_cache().clone();
        if let Some(cached) = cache.get(limit_of_recorded) {
            return Ok(snapshot.into_iter().chain(cached).take(limit).collect());
        }

        let repo = self.repo().clone();
        let evolution = on_blocking_thread(move || async move {
            let evolution = walk_predecessors(&repo, slice::from_ref(recorded.id()))
                // The commits that were squashed into the change are evolution entries of other changes.
                .try_filter(|entry| future::ready(entry.commit.change_id() == recorded.change_id()))
                .take(limit_of_recorded)
                .map_ok(EvolutionEntry::recorded)
                .try_collect::<Vec<_>>()
                .await?;
            cache.insert(&evolution, limit_of_recorded);

            Ok::<_, EvolutionError>(evolution)
        })
        .await?;

        Ok(snapshot.into_iter().chain(evolution).take(limit).collect())
    }

    /// Returns an entry whose interdiff is the change from `reviewed`, a version of the change of the commit at
    /// `index` that the user reviewed, as [`Commit::to_reviewed`] gave it, to the version that the stack shows, or
    /// `None` if the stack shows that version. The interdiff first rebases the reviewed trees onto the parents that the
    /// commit has now, so that a rebase doesn't show, and its files are empty when the reviewed trees are gone from the
    /// repository.
    ///
    /// # Panics
    ///
    /// If `index` is outside the stack.
    pub fn since_review(&self, index: usize, reviewed: &ReviewedCommit) -> Option<EvolutionEntry> {
        let commit = &self.commits()[index];
        let recorded = commit.recorded();
        if commit.tree().tree_ids() == &reviewed.tree
            && commit.parent_tree().tree_ids() == &reviewed.parent_tree
            && reviewed.description == recorded.description()
        {
            return None;
        }

        Some(EvolutionEntry {
            commit_id: commit_id(recorded.id()),
            timestamp: None,
            origin: Origin::SinceReview,
            description: recorded.description().to_owned(),
            id: EntryId::SinceReview,
            source: Source::SinceReview {
                reviewed: reviewed.clone(),
                parent_tree: commit.parent_tree().clone(),
                tree: commit.tree().clone(),
            },
        })
    }

    /// Keeps the entries that changed the commit at `index`, in their original order. Also returns the newest
    /// retained entry's interdiff if the check computed it, so the caller can use it to list that entry's files.
    pub async fn changed_evolution_entries(&self, index: usize, entries: Vec<EvolutionEntry>) -> ListedEvolution {
        let (changed, newest_interdiff) = {
            let mut checks: FuturesUnordered<_> = entries
                .iter()
                .enumerate()
                .map(|(position, entry)| async move { (position, self.check_entry(index, entry).await) })
                .collect();
            let mut changed = vec![false; entries.len()];
            let mut newest = entries.len();
            let mut newest_interdiff = None;

            // Process completed checks as they arrive so that a slow entry can't hold up the release of other diffs.
            while let Some((position, change)) = checks.next().await {
                if let EntryChange::Changed(interdiff) = change {
                    changed[position] = true;
                    if position < newest {
                        newest = position;
                        newest_interdiff = interdiff;
                    }
                }
            }
            (changed, newest_interdiff)
        };

        ListedEvolution {
            entries: entries
                .into_iter()
                .zip(changed)
                .filter_map(|(entry, changed)| changed.then_some(entry))
                .collect(),
            newest_interdiff,
        }
    }

    /// Whether `entry`, an evolution entry of the commit at `index` in [`commits`](Self::commits), changed the
    /// commit: whether its [`interdiff`](Self::interdiff) changed the description or has a file, or failed. The stacks
    /// that load after this one keep the answers for the commits that jj recorded, so only a snapshot's interdiff and
    /// the change since the review are computed again.
    ///
    /// # Panics
    ///
    /// If `index` is outside the stack.
    pub async fn entry_changes_commit(&self, index: usize, entry: &EvolutionEntry) -> bool {
        matches!(self.check_entry(index, entry).await, EntryChange::Changed(_))
    }

    async fn check_entry(&self, index: usize, entry: &EvolutionEntry) -> EntryChange {
        let cache = self.commits()[index].evolution_cache().clone();
        let recorded = match &entry.source {
            Source::Recorded { commit, .. } => Some(commit.id().clone()),
            Source::SinceReview { .. } | Source::Snapshot { .. } => None,
        };
        if let Some(id) = &recorded
            && let Some(&changes) = cache
                .0
                .lock()
                .expect("no thread panics while it holds the lock")
                .changes_commit
                .get(id)
        {
            return if changes {
                EntryChange::Changed(None)
            } else {
                EntryChange::Unchanged
            };
        }

        let change = match self.interdiff(entry).await {
            Ok(interdiff) if interdiff.is_empty() => EntryChange::Unchanged,
            Ok(interdiff) => EntryChange::Changed(Some(interdiff)),
            // Keep the entry so its document can show the error when the user opens it.
            Err(_) => EntryChange::Changed(None),
        };

        if let Some(id) = recorded {
            cache
                .0
                .lock()
                .expect("no thread panics while it holds the lock")
                .changes_commit
                .insert(id, matches!(change, EntryChange::Changed(_)));
        }

        change
    }

    /// Returns the description and the files that `entry` changed against the previous version of its change, the
    /// entry of the same change that it was rewritten from. That version is first rebased onto the parents of `entry`,
    /// so that the changes that only come from a rebase don't show. So a squash shows what it moved into the change,
    /// whereas `jj evolog -p` compares it with all the commits that it was rewritten from, which already hold those
    /// changes. An entry that wasn't rewritten from an entry of the same change, such as the first one of a change, or
    /// one that `jj split` created, shows all its files against its parents, and its whole description.
    pub async fn interdiff(&self, entry: &EvolutionEntry) -> Result<Interdiff, BackendError> {
        let repo = self.repo().clone();
        let source = entry.source.clone();
        let description = entry.description.clone();
        let options = self.workspace().conflict_options().clone();

        on_blocking_thread(move || async move {
            let store = repo.store();
            let (old_description, from, to, copies) = match source {
                Source::SinceReview {
                    reviewed,
                    parent_tree,
                    tree,
                } => {
                    let tree_of =
                        |ids: Merge<TreeId>| MergedTree::new(store.clone(), ids, ConflictLabels::from_vec(Vec::new()));
                    let old_description = reviewed.description;
                    let (reviewed_tree, reviewed_parent_tree) = (tree_of(reviewed.tree), tree_of(reviewed.parent_tree));

                    for reviewed in [&reviewed_tree, &reviewed_parent_tree] {
                        match reviewed
                            .tree_ids()
                            .try_map_async(|id| store.get_tree(RepoPathBuf::root(), id))
                            .await
                        {
                            Ok(_) => {}
                            // The trees of a version that nothing refers to anymore go away when jj collects garbage,
                            // and then nothing tells which files changed since.
                            Err(BackendError::ObjectNotFound { .. }) => {
                                return Ok(Interdiff {
                                    old_description,
                                    description,
                                    files: Vec::new(),
                                });
                            }
                            Err(error) => return Err(error),
                        }
                    }

                    let rebased = MergedTree::merge(Merge::from_vec(vec![
                        (parent_tree, "current parents".to_owned()),
                        (reviewed_parent_tree, "reviewed parents".to_owned()),
                        (reviewed_tree, "reviewed version".to_owned()),
                    ]))
                    .await?;

                    (old_description, rebased, tree, CopyRecords::default())
                }

                Source::Snapshot { recorded, tree } => {
                    let mut copies = CopyRecords::default();
                    copies.add_records(tree_copies(
                        store,
                        &recorded.tree(),
                        recorded.id(),
                        &tree,
                        recorded.id(),
                    )?);

                    (recorded.description().to_owned(), recorded.tree(), tree, copies)
                }

                Source::Recorded { commit, predecessors } => {
                    let mut predecessors =
                        futures::future::try_join_all(predecessors.iter().map(|id| store.get_commit_async(id))).await?;
                    // The commits that a squash moved in are predecessors too, but the change is against what the
                    // commit looked like before. Against all predecessors, a squash would change nothing, because
                    // their merge already holds what it moved in.
                    predecessors.retain(|predecessor| predecessor.change_id() == commit.change_id());

                    let old_description = predecessors
                        .first()
                        .map_or_else(String::new, |predecessor| predecessor.description().to_owned());
                    let (from, roots) = if predecessors.is_empty() {
                        (commit.parent_tree(repo.index()).await?, commit.parent_ids().to_vec())
                    } else {
                        (
                            rebase_to_dest_parent(repo.index(), &predecessors, &commit).await?,
                            predecessors
                                .iter()
                                .map(|predecessor| predecessor.id().clone())
                                .collect(),
                        )
                    };
                    let copies = commit_copies(store, &roots, slice::from_ref(commit.id())).await?;

                    (old_description, from, commit.tree(), copies)
                }
            };

            Ok(Interdiff {
                old_description,
                description,
                files: changed_files(&from, &to, &copies, &options).await?,
            })
        })
        .await
    }
}

/// An evolution entry of a change, as `jj evolog` lists them: a commit that jj recorded for the change when it created
/// or rewrote it, or jujuba's snapshot of the working copy.
#[derive(Clone, Debug)]
pub struct EvolutionEntry {
    /// The ID of the entry's commit. For a snapshot, it is the ID of the commit that the snapshot amends, as in
    /// [`CommitMetadata::commit_id`](crate::CommitMetadata::commit_id).
    pub commit_id: CommitId,

    /// When jj wrote the entry's commit, or when jujuba took the snapshot, or `None` if the commit holds a time
    /// that jiff can't represent.
    pub timestamp: Option<ZonedDateTime>,

    pub origin: Origin,
    pub description: String,
    id: EntryId,
    source: Source,
}

impl EvolutionEntry {
    /// Whether the entry is the version that the user reviewed, `reviewed`: whether the entry has the reviewed tree and
    /// description. The change since the review is no version.
    pub fn is_reviewed(&self, reviewed: &ReviewedCommit) -> bool {
        let tree = match &self.source {
            Source::Recorded { commit, .. } => commit.tree_ids(),
            Source::Snapshot { tree, .. } => tree.tree_ids(),
            Source::SinceReview { .. } => return false,
        };

        tree == &reviewed.tree && reviewed.description == self.description
    }

    /// What the entry is, by which a later listing of the change's entries finds it again.
    pub fn id(&self) -> &EntryId {
        &self.id
    }

    fn recorded(entry: CommitEvolutionEntry) -> Self {
        let commit = entry.commit;

        Self {
            commit_id: commit_id(commit.id()),
            id: EntryId::Recorded(commit_id(commit.id())),
            timestamp: commit.committer().timestamp.to_zoned().ok(),
            origin: entry.operation.as_ref().map_or(Origin::Unknown, |operation| {
                Origin::Operation(operation.metadata().description.clone())
            }),
            description: commit.description().to_owned(),
            source: Source::Recorded {
                predecessors: entry
                    .operation
                    .as_ref()
                    .and_then(|operation| operation.predecessors_for_commit(commit.id()))
                    .unwrap_or_default()
                    .to_vec(),
                commit,
            },
        }
    }
}

/// What an evolution entry is, which tells it from the other entries of its change, also in a later listing of them,
/// and in a later run of the app, which keeps it encoded.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum EntryId {
    /// The commit with this ID, which jj recorded.
    Recorded(CommitId),

    /// jujuba's snapshot of the working copy. A change has at most one, its newest entry, which a later snapshot
    /// replaces.
    Snapshot,

    /// The change from the version that the user reviewed to the current one.
    SinceReview,
}

/// What created an evolution entry of a change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The jj operation with this description, such as `snapshot working copy`.
    Operation(String),

    /// jujuba's snapshot of the working copy, which jj hasn't recorded yet.
    Snapshot,

    /// An unknown operation: the version of jj that wrote it didn't record which commits each operation rewrote.
    Unknown,

    /// Not an entry that jj recorded, but the change from the version that the user reviewed to the current one, as
    /// [`Stack::since_review`] makes it.
    SinceReview,
}

/// An error that prevented listing the evolution of a change.
#[derive(Debug, thiserror::Error)]
#[error("Failed to walk the evolution of the change")]
pub struct EvolutionError(#[from] WalkPredecessorsError);

/// A version of a commit that the user reviewed: its trees and its description, which outlast the commit, and also
/// cover a version that jj never recorded, such as a snapshot of the working copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewedCommit {
    /// The tree that the stack showed for the commit.
    tree: Merge<TreeId>,

    /// The tree of the commit's parents, which the tree's changes were against.
    parent_tree: Merge<TreeId>,

    /// The description that the stack showed for the commit.
    description: String,
}

impl ReviewedCommit {
    /// Encodes the version as text, for the app to keep: each tree as the hex IDs of the terms of its merge,
    /// comma-separated, the tree first, then a space and the tree of the parents, and then a newline and the
    /// description.
    pub fn encode(&self) -> String {
        let encode = |tree: &Merge<TreeId>| tree.iter().map(TreeId::hex).join(",");

        format!(
            "{} {}\n{}",
            encode(&self.tree),
            encode(&self.parent_tree),
            self.description
        )
    }

    /// Decodes a version that [`encode`](Self::encode) encoded, or returns `None` if `encoded` isn't such an
    /// encoding.
    pub fn decode(encoded: &[u8]) -> Option<Self> {
        let decode = |tree: &str| {
            let ids: Option<Vec<TreeId>> = tree
                .split(',')
                .map(|id| TreeId::try_from_hex(id).filter(|id| !id.as_bytes().is_empty()))
                .collect();

            ids.filter(|ids| ids.len() % 2 == 1).map(Merge::from_vec)
        };
        let encoded = str::from_utf8(encoded).ok()?;
        let (trees, description) = encoded.split_once('\n')?;
        let (tree, parent_tree) = trees.split_once(' ')?;

        Some(Self {
            tree: decode(tree)?,
            parent_tree: decode(parent_tree)?,
            description: description.to_owned(),
        })
    }
}

impl Commit {
    /// The trees and the description that the stack shows for the commit, to keep as the version that the user
    /// reviewed.
    pub fn to_reviewed(&self) -> ReviewedCommit {
        ReviewedCommit {
            tree: self.tree().tree_ids().clone(),
            parent_tree: self.parent_tree().tree_ids().clone(),
            description: self.metadata.description.clone(),
        }
    }

    /// Whether the stack shows the same trees and description for the commit as for `other`, so that
    /// [`to_reviewed`](Self::to_reviewed) gives the same version for both.
    pub fn shows_same_version(&self, other: &Self) -> bool {
        self.metadata.description == other.metadata.description
            && self.tree().tree_ids() == other.tree().tree_ids()
            && self.parent_tree().tree_ids() == other.parent_tree().tree_ids()
    }
}

/// What an evolution entry changed against the previous version of its change: its description and its files.
#[derive(Debug)]
pub struct Interdiff {
    /// The description before the entry: that of the previous version of its change, or of the version that the user
    /// reviewed for the change since the review, or empty for an entry that wasn't rewritten from an entry of the same
    /// change.
    pub old_description: String,

    /// The entry's description.
    pub description: String,

    pub files: Vec<ChangedFile>,
}

impl Interdiff {
    /// Whether the entry changed nothing: neither its description nor a file.
    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.old_description == self.description
    }
}

/// The evolution entries that change a commit, and any interdiff computed for the first entry.
#[derive(Debug, Default)]
pub struct ListedEvolution {
    pub entries: Vec<EvolutionEntry>,
    pub newest_interdiff: Option<Interdiff>,
}

enum EntryChange {
    Unchanged,
    Changed(Option<Interdiff>),
}

/// The evolution entries that jj recorded for a commit of a stack, once a walk found them, which the copies of the
/// commit in the stacks that load later share.
///
/// A commit ID fixes the evolution entries of the commit, which jj finds by walking back through the operations, so a
/// walk for the same commit needn't run again. A stack keeps the evolution entries of its commits only, so they go away
/// with the commits.
#[derive(Clone, Debug, Default)]
pub(crate) struct EvolutionCache(Arc<Mutex<CachedEvolution>>);

impl EvolutionCache {
    /// Returns the first `limit` evolution entries, if a walk found them.
    fn get(&self, limit: usize) -> Option<Vec<EvolutionEntry>> {
        let cache = self.0.lock().expect("no thread panics while it holds the lock");
        let recorded = cache.recorded.as_ref()?;

        (recorded.complete || recorded.evolution.len() >= limit)
            .then(|| recorded.evolution.iter().take(limit).cloned().collect())
    }

    /// Keeps `evolution`, the entries that a walk with `limit` found.
    fn insert(&self, evolution: &[EvolutionEntry], limit: usize) {
        let mut cache = self.0.lock().expect("no thread panics while it holds the lock");
        cache.recorded = Some(RecordedEvolution {
            evolution: evolution.to_vec(),
            complete: evolution.len() < limit,
        });
    }
}

/// Where the files of an evolution entry come from.
#[derive(Clone, Debug)]
enum Source {
    /// A commit that jj recorded.
    Recorded {
        commit: jj_lib::commit::Commit,

        /// The commits that jj rewrote into this one: the previous evolution entry of the change, and the commits that
        /// were squashed into it.
        predecessors: Vec<backend::CommitId>,
    },

    /// The change from a version that the user reviewed, rebased onto the parents that the commit has now, to the
    /// commit's current tree.
    SinceReview {
        reviewed: ReviewedCommit,

        /// The tree of the commit's current parents.
        parent_tree: MergedTree,

        tree: MergedTree,
    },

    /// A snapshot of the working copy, which amends the working-copy commit that jj recorded last.
    Snapshot {
        recorded: jj_lib::commit::Commit,
        tree: MergedTree,
    },
}

/// What the walks and the interdiffs of a commit's evolution found.
#[derive(Debug, Default)]
struct CachedEvolution {
    /// The entries that a walk found, once one did.
    recorded: Option<RecordedEvolution>,

    /// Whether the interdiff of each recorded entry changes something, by the entry's commit, which never changes.
    changes_commit: HashMap<backend::CommitId, bool>,
}

/// The evolution entries that a walk found for a commit.
#[derive(Debug)]
struct RecordedEvolution {
    evolution: Vec<EvolutionEntry>,

    /// Whether the walk found all evolution entries, rather than stopping at a limit.
    complete: bool,
}
