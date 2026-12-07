use std::{
    collections::{HashMap, HashSet},
    slice,
    sync::Arc,
};

use futures::{StreamExt as _, TryStreamExt as _};
use jiff::Zoned;
use jj_lib::{
    backend::{self, BackendError, MergedTreeValue},
    commit::{conflict_label_for_commits, find_recursive_merge_commits},
    conflicts::ConflictMaterializeOptions,
    copies::{CopiesTreeDiffEntry, CopyOperation, CopyRecords},
    graph::TopoGroupedGraph,
    id_prefix::IdPrefixIndex,
    matchers::EverythingMatcher,
    merge::{Diff, Merge},
    merged_tree::MergedTree,
    repo::{ReadonlyRepo, Repo as _},
    repo_path::{RepoPath as JjRepoPath, RepoPathBuf},
    revset::{ResolvedRevsetExpression, Revset, RevsetEvaluationError},
    view::View,
};
use model::{ChangeId, CommitId, RepoPath};

use crate::{
    CopyKind, CopySource, FileVersion, WorkingCopy, WorkingCopyFiles, convert,
    copies::{CopyTracking, TrackedCopies, commit_copies},
    evolution::EvolutionCache,
    range::{Range, RangeEnd, RangeError, RevsetError},
    workspace::{LoadError, Workspace},
};

#[cfg(test)]
mod tests;

/// The commits under review in a workspace: the commits of a [`Range`], and the base commits below them, as they were
/// at one operation of the repository, with the working-copy commit's files snapshotted from the working copy once
/// [`working_copy`](Self::working_copy) says so.
///
/// The stack doesn't change when the repository does: a [`LiveStack`](crate::LiveStack) loads a new stack. It is cheap
/// to clone and can be sent to other threads.
#[derive(Clone, Debug)]
pub struct Stack {
    workspace: Workspace,

    /// The repository at the stack's operation.
    repo: Arc<ReadonlyRepo>,

    range: Range,

    /// The commits of the range, in the order of `jj log`.
    commits: Vec<Arc<Commit>>,

    /// The index of each commit in `commits`, by its ID.
    indices: Arc<HashMap<backend::CommitId, usize>>,

    /// The heads of the range's base.
    base: Arc<[CommitMetadata]>,

    working_copy: Option<WorkingCopy>,
}

impl Stack {
    /// Loads the stack of `range` in `workspace` from `repo`. The commits that `previous` holds with the same IDs and
    /// with the files that jj recorded keep their files, because a commit ID fixes the commit's tree and its parents.
    ///
    /// The working-copy commit, if it is in the range, shows the files that jj recorded, in the state
    /// [`WorkingCopyFiles::Pending`].
    pub(crate) async fn load(
        workspace: Workspace,
        repo: Arc<ReadonlyRepo>,
        range: Range,
        previous: Option<&Self>,
    ) -> Result<Self, LoadError> {
        let env = workspace.revset_env(&repo);
        let (base, head) = range.resolve(&env, &repo).map_err(LoadError::Range)?;
        let prefix_context = env.new_id_prefix_context();
        let prefixes = prefix_context.populate(repo.as_ref()).ok();

        let base_ids = evaluate(base.heads(), &repo).await.map_err(|error| {
            LoadError::Range(RangeError {
                end: RangeEnd::Base,
                error: error.into(),
            })
        })?;

        let working_copy_id = repo.view().get_wc_commit_id(workspace.workspace_name());

        let ids = {
            let revset = base.range(&head).evaluate(repo.as_ref()).map_err(RevsetError::from)?;
            in_log_order(revset.as_ref(), working_copy_id, usize::MAX)
                .await
                .map_err(RevsetError::from)?
        };

        let indices: HashMap<_, _> = ids.iter().enumerate().map(|(index, id)| (id.clone(), index)).collect();
        let base_indices: HashMap<_, _> = base_ids.iter().enumerate().map(|(index, id)| (id, index)).collect();
        let bookmarks = Bookmarks::new(repo.view());
        let options = workspace.conflict_options();

        let commits = futures::future::try_join_all(ids.iter().map(async |id| {
            let parents_of = |commit: &jj_lib::commit::Commit| {
                commit
                    .parent_ids()
                    .iter()
                    .map(|id| match (indices.get(id), base_indices.get(id)) {
                        (Some(&index), _) => Parent::Stack(index),
                        (None, Some(&index)) => Parent::Base(index),
                        (None, None) => Parent::Elided,
                    })
                    .collect()
            };

            let commit = match previous.and_then(|previous| previous.commit_with_recorded_files(id)) {
                // The bookmarks and the parents' indices may have changed.
                Some(previous) => Commit {
                    metadata: CommitMetadata::new(&previous.recorded, &bookmarks, prefixes.as_ref(), &repo).await,
                    parents: parents_of(&previous.recorded),
                    ..previous.clone()
                },

                None => {
                    let recorded = repo.store().get_commit_async(id).await?;
                    let parent_tree = recorded.parent_tree(repo.index()).await?;
                    let tree = recorded.tree();
                    let copies =
                        commit_copies(repo.store(), recorded.parent_ids(), slice::from_ref(recorded.id())).await?;
                    let files: Arc<[_]> = changed_files(&parent_tree, &tree, &copies, options).await?.into();

                    Commit {
                        metadata: CommitMetadata::new(&recorded, &bookmarks, prefixes.as_ref(), &repo).await,
                        parents: parents_of(&recorded),
                        files: files.clone(),
                        recorded,
                        recorded_parent_tree: parent_tree.clone(),
                        recorded_files: files,
                        parent_tree,
                        tree,
                        evolution_cache: EvolutionCache::default(),
                    }
                }
            };

            Ok::<_, LoadError>(Arc::new(commit))
        }))
        .await?;

        let base = futures::future::try_join_all(base_ids.iter().map(async |id| {
            let commit = repo.store().get_commit_async(id).await?;
            Ok::<_, LoadError>(CommitMetadata::new(&commit, &bookmarks, prefixes.as_ref(), &repo).await)
        }))
        .await?
        .into();

        let working_copy = working_copy_id
            .and_then(|id| indices.get(id))
            .map(|&index| WorkingCopy {
                index,
                files: WorkingCopyFiles::Pending,
            });

        Ok(Self {
            workspace,
            repo,
            range,
            commits,
            indices: Arc::new(indices),
            base,
            working_copy,
        })
    }

    /// The workspace of the stack, which reads the contents of its files.
    pub fn workspace(&self) -> &Workspace {
        &self.workspace
    }

    /// The range that the stack holds the commits of.
    pub fn range(&self) -> &Range {
        &self.range
    }

    /// The commits of the range in the order of `jj log`: each commit before its parents, the commits of a branch
    /// together, and the branch of the working-copy commit first.
    pub fn commits(&self) -> &[Arc<Commit>] {
        &self.commits
    }

    /// The heads of the range's base, which the commits of the range are based on, for example the `trunk()` commit.
    ///
    /// Their files aren't loaded, because they aren't under review, and they would take long to load for a large
    /// commit, such as the merge of a long-lived branch.
    pub fn base(&self) -> &[CommitMetadata] {
        &self.base
    }

    /// The working-copy commit, and where its files come from, or `None` if it isn't in the range.
    ///
    /// Without the working-copy commit, no commit shows the files of the working copy. When the working-copy commit is
    /// a head of the range's base, as with the base `@`, its descendants in the range show the files that jj recorded
    /// for them, not rebased onto the files of the working copy.
    pub fn working_copy(&self) -> Option<&WorkingCopy> {
        self.working_copy.as_ref()
    }

    /// The version of the file at `path` in the files that the stack shows for the working-copy commit, such as those
    /// of a snapshot of the working copy, or `None` if they have no file there or the working-copy commit isn't in the
    /// range.
    ///
    /// It reads the trees, which takes a read of the store per directory of `path` that isn't cached yet.
    pub async fn working_copy_version(&self, path: &RepoPath) -> Result<Option<FileVersion>, BackendError> {
        let Some(working_copy) = &self.working_copy else {
            return Ok(None);
        };
        let tree = self.commits[working_copy.index].tree();
        let value = tree.path_value(convert::jj_repo_path(path)).await?;

        Ok(FileVersion::new(
            value,
            tree.labels(),
            self.workspace.conflict_options(),
        ))
    }

    /// The repository at the stack's operation.
    pub(crate) fn repo(&self) -> &Arc<ReadonlyRepo> {
        &self.repo
    }

    /// Returns this stack with `files` as the source of the working-copy commit's files, and the files of the
    /// working-copy commit and its descendants replaced by those that jj recorded.
    ///
    /// # Panics
    ///
    /// If the working-copy commit isn't in the stack.
    pub(crate) fn with_recorded_working_copy(&self, files: WorkingCopyFiles) -> Self {
        let index = self
            .working_copy
            .as_ref()
            .expect("the working-copy commit is in the stack")
            .index;

        let commits = self
            .commits
            .iter()
            .map(|commit| {
                if commit.shows_recorded_files() {
                    return commit.clone();
                }

                Arc::new(Commit {
                    files: commit.recorded_files.clone(),
                    parent_tree: commit.recorded_parent_tree.clone(),
                    tree: commit.recorded.tree(),
                    ..Commit::clone(commit)
                })
            })
            .collect();

        Self {
            commits,
            working_copy: Some(WorkingCopy { index, files }),
            ..self.clone()
        }
    }

    /// Returns this stack with the files of the working-copy commit replaced by those of a snapshot whose tree is
    /// `tree`, taken at `taken_at`, and with its descendants rebased onto it, as jj would rebase them after the
    /// snapshot.
    ///
    /// `changed` lists the paths whose files differ between the commit's current tree and `tree`, if they are known,
    /// so that only their files are compared again.
    ///
    /// The files show the copies and renames of `known`, the last copies that a tracking found for the commit, if
    /// they start from the same parents. When the snapshot may copy or rename a file and `known` doesn't come from the
    /// same trees, this also returns the tracking that finds the snapshot's own copies, which
    /// [`with_tracked_copies`](Self::with_tracked_copies) gives the stack later, so that the stack doesn't wait for it.
    ///
    /// # Panics
    ///
    /// If the working-copy commit isn't in the stack.
    pub(crate) async fn with_snapshot(
        &self,
        tree: &MergedTree,
        changed: Option<&[RepoPathBuf]>,
        taken_at: Zoned,
        known: Option<&TrackedCopies>,
    ) -> Result<(Self, Option<CopyTracking>), BackendError> {
        let working_copy_index = self
            .working_copy
            .as_ref()
            .expect("the working-copy commit is in the stack")
            .index;
        let options = self.workspace.conflict_options();
        let mut commits = self.commits.clone();

        let commit = &commits[working_copy_index];
        let recorded = &commit.recorded;
        // A copy needs a path that appears, and a rename one that disappears too, so a snapshot that only modifies
        // files keeps the copies that the commit has, which are none when no file has a source.
        let had_copies = commit.files.iter().any(|file| file.source.is_some());
        let may_copy = match changed {
            Some(changed) if !had_copies => adds_or_deletes(&commit.tree, tree, changed).await?,
            Some(_) | None => true,
        };
        let known = known.filter(|known| may_copy && known.trees.0 == *commit.parent_tree.tree_ids());
        let tracking = (may_copy && known.is_none_or(|known| known.trees.1 != *tree.tree_ids())).then(|| {
            CopyTracking::new(
                self.repo.store().clone(),
                (commit.parent_tree.clone(), recorded.parent_ids()[0].clone()),
                (tree.clone(), recorded.id().clone()),
            )
        });
        let records = known.map_or(&[][..], |known| &known.records[..]);
        // A copy or rename involves two paths, so the files of the snapshot are diffed again as a whole while the
        // working-copy commit has one, rather than at the changed paths only.
        let has_copies = !records.is_empty() || had_copies;
        let mut copies = CopyRecords::default();
        copies.add_records(records.iter().cloned());
        let files = match changed {
            Some(changed) if !has_copies => {
                update_files(&commit.files, &commit.parent_tree, tree, changed, options).await?
            }
            _ => changed_files(&commit.parent_tree, tree, &copies, options).await?.into(),
        };
        commits[working_copy_index] = Arc::new(Commit {
            files,
            tree: tree.clone(),
            ..Commit::clone(commit)
        });

        // The paths that a descendant's files may differ at: those that changed in the working-copy commit.
        let changed: Option<HashSet<RepoPath>> =
            changed.map(|changed| changed.iter().map(|path| convert::repo_path(path)).collect());

        // The commits come before their parents, so the descendants of the working-copy commit come before it, and
        // each of them after its own descendants.
        let mut rebased = vec![false; commits.len()];
        rebased[working_copy_index] = true;

        for index in (0..working_copy_index).rev() {
            let commit = &commits[index];
            let has_rebased_parent = commit
                .parents
                .iter()
                .any(|parent| matches!(*parent, Parent::Stack(parent) if rebased[parent]));
            if !has_rebased_parent {
                continue;
            }

            rebased[index] = true;
            let parent_tree = self
                .merged_tree(commit.recorded.parent_ids().to_vec(), &commits)
                .await?;

            // The labels of the sides of a conflict are those that jj gives them when it rebases the commit, so that
            // the conflict reads the same once jj records the snapshot. Only the destination's label differs: jj names
            // the commits that it rewrites the parents into, whose IDs jujuba can't know, so this names the parents
            // as jj recorded them.
            let parents_label = conflict_label_for_commits(&commit.recorded.parents().await?);
            let tree = MergedTree::merge(Merge::from_vec(vec![
                (parent_tree.clone(), format!("{parents_label} (rebase destination)")),
                (
                    commit.recorded_parent_tree.clone(),
                    format!("{parents_label} (parents of rebased revision)"),
                ),
                (
                    commit.recorded.tree(),
                    format!("{} (rebased revision)", commit.recorded.conflict_label()),
                ),
            ]))
            .await?;

            // The rebase changes files only at the paths that changed in the working-copy commit. At such a path, a
            // descendant that changes the file neither now nor as jj recorded it shows the file of its new parents. So
            // a descendant that changes none of these paths, now or as jj recorded it, keeps its files. A conflicted
            // tree is the exception: it holds each of its conflicted paths with as many terms as the tree has, so when
            // the tree gains or loses terms, the files at its other conflicted paths change too. So only a descendant
            // whose trees are all resolved keeps its files.
            let resolved = [&parent_tree, &tree, &commit.parent_tree, &commit.tree]
                .into_iter()
                .all(|tree| tree.tree_ids().is_resolved());
            let keeps_files = resolved
                && changed.as_ref().is_some_and(|changed| {
                    commit
                        .files
                        .iter()
                        .chain(commit.recorded_files.iter())
                        .all(|file| !changed.contains(&file.path))
                });
            let files = if keeps_files {
                commit.files.clone()
            } else {
                let recorded = &commit.recorded;
                let copies =
                    commit_copies(self.repo.store(), recorded.parent_ids(), slice::from_ref(recorded.id())).await?;
                changed_files(&parent_tree, &tree, &copies, options).await?.into()
            };

            commits[index] = Arc::new(Commit {
                files,
                parent_tree,
                tree,
                ..Commit::clone(commit)
            });
        }

        let stack = Self {
            commits,
            working_copy: Some(WorkingCopy {
                index: working_copy_index,
                files: WorkingCopyFiles::Snapshot { taken_at },
            }),
            ..self.clone()
        };

        Ok((stack, tracking))
    }

    /// Returns this stack with the files of the working-copy commit's snapshot showing the copies and renames of
    /// `tracked`. Returns `None` if the stack shows another snapshot than the one that `tracked` comes from, or if the
    /// files already show the same copies.
    pub(crate) async fn with_tracked_copies(&self, tracked: &TrackedCopies) -> Result<Option<Self>, BackendError> {
        let Some(WorkingCopy {
            index,
            files: WorkingCopyFiles::Snapshot { .. },
        }) = &self.working_copy
        else {
            return Ok(None);
        };
        let commit = &self.commits[*index];
        if (commit.parent_tree.tree_ids(), commit.tree.tree_ids()) != (&tracked.trees.0, &tracked.trees.1) {
            return Ok(None);
        }

        let mut copies = CopyRecords::default();
        copies.add_records(tracked.records.iter().cloned());
        let files = changed_files(
            &commit.parent_tree,
            &commit.tree,
            &copies,
            self.workspace.conflict_options(),
        )
        .await?;
        let shows_same = files
            .iter()
            .map(|file| (&file.path, &file.source))
            .eq(commit.files.iter().map(|file| (&file.path, &file.source)));
        if shows_same {
            return Ok(None);
        }

        let mut commits = self.commits.clone();
        commits[*index] = Arc::new(Commit {
            files: files.into(),
            ..Commit::clone(commit)
        });

        Ok(Some(Self {
            commits,
            ..self.clone()
        }))
    }

    /// Returns the merge of the trees of the commits with `ids`, as jj merges the parents of a merge commit. For a
    /// commit of this stack, which `commits` holds, the merge takes the tree that the stack shows rather than the one
    /// that jj recorded.
    pub(crate) async fn merged_tree(
        &self,
        ids: Vec<backend::CommitId>,
        commits: &[Arc<Commit>],
    ) -> Result<MergedTree, BackendError> {
        let store = self.repo.store();

        let tree = async |id: &backend::CommitId| match self.indices.get(id) {
            Some(&index) => {
                let commit = &commits[index];
                Ok::<_, BackendError>((commit.tree.clone(), commit.recorded.conflict_label()))
            }
            None => {
                let commit = store.get_commit_async(id).await?;
                Ok((commit.tree(), commit.conflict_label()))
            }
        };

        if let [id] = ids.as_slice() {
            return Ok(tree(id).await?.0);
        }

        let merge = find_recursive_merge_commits(store, self.repo.index(), ids).await?;
        MergedTree::merge(merge.try_map_async(tree).await?).await
    }

    /// Returns the commit with `id` if the stack holds it with the files that jj recorded for it.
    fn commit_with_recorded_files(&self, id: &backend::CommitId) -> Option<&Commit> {
        let commit = &self.commits[*self.indices.get(id)?];
        commit.shows_recorded_files().then_some(commit)
    }
}

/// A commit of the [`Stack`], its parents, and the files that it changes.
#[derive(Clone, Debug)]
pub struct Commit {
    pub metadata: CommitMetadata,

    /// The parents of the commit, in jj's order: the first parent first.
    pub parents: Vec<Parent>,

    /// The files that the commit changes against its parent, or against the merge of its parents' trees for a merge
    /// commit, as `jj diff` shows them, in path order.
    pub files: Arc<[ChangedFile]>,

    /// The commit as jj recorded it.
    recorded: jj_lib::commit::Commit,

    /// The tree that jj recorded for the commit's parent, or the merge of the trees of its parents.
    recorded_parent_tree: MergedTree,

    /// The files that the commit changes as jj recorded it, which `files` are while the commit shows its recorded
    /// trees.
    recorded_files: Arc<[ChangedFile]>,

    /// The tree that `files` start from: the recorded tree of the parents, or for a descendant of the working-copy
    /// commit, the tree of its parents after a snapshot.
    parent_tree: MergedTree,

    /// The tree that `files` end in: the recorded tree, or for the working-copy commit, the tree of a snapshot, and
    /// for its descendants, their tree rebased onto the snapshot.
    tree: MergedTree,

    evolution_cache: EvolutionCache,
}

impl Commit {
    /// Returns whether the commit shows the files that jj recorded, rather than those of a snapshot of the working copy
    /// or those of a rebase onto it.
    pub fn shows_recorded_files(&self) -> bool {
        self.tree.tree_ids_and_labels() == self.recorded.tree().tree_ids_and_labels()
            && self.parent_tree.tree_ids_and_labels() == self.recorded_parent_tree.tree_ids_and_labels()
    }

    /// The commit as jj recorded it.
    pub(crate) fn recorded(&self) -> &jj_lib::commit::Commit {
        &self.recorded
    }

    /// The tree that the commit's files end in.
    pub(crate) fn tree(&self) -> &MergedTree {
        &self.tree
    }

    /// The tree that the commit's files start from.
    pub(crate) fn parent_tree(&self) -> &MergedTree {
        &self.parent_tree
    }

    /// The cache of the evolution entries that jj recorded for the commit, and of whether each changed the commit.
    pub(crate) fn evolution_cache(&self) -> &EvolutionCache {
        &self.evolution_cache
    }
}

/// A parent of a commit of the [`Stack`], for drawing the graph of the commits as `jj log` does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Parent {
    /// The commit at this index of [`Stack::commits`].
    Stack(usize),

    /// The base commit at this index of [`Stack::base`].
    Base(usize),

    /// An ancestor of the base commits, which the graph shows as an elided edge.
    Elided,
}

/// The IDs, the description, the time and the bookmarks of a commit, and whether it is the root commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitMetadata {
    pub change_id: ChangeId,

    /// The length of the shortest prefix of the change ID that names the commit, which `jj log` highlights: unique
    /// among the commits of `revsets.short-prefixes`, and unlike the names of bookmarks and tags.
    pub change_id_prefix_len: usize,

    pub commit_id: CommitId,
    pub description: String,

    /// When the author wrote the commit, or `None` if the commit holds a time that jiff can't represent, which only a
    /// corrupt or forged commit does.
    pub authored: Option<Zoned>,

    /// The local bookmarks that point to the commit, in the order of their names.
    pub bookmarks: Vec<String>,

    /// Whether the commit is the root commit, the empty commit that every other commit descends from, which `jj log`
    /// shows as `root()`.
    pub is_root: bool,
}

impl CommitMetadata {
    /// The metadata of `commit`, with its bookmarks of `bookmarks` and the length of its change ID's shortest unique
    /// prefix in `prefixes`, or the whole ID without them.
    pub(crate) async fn new(
        commit: &jj_lib::commit::Commit,
        bookmarks: &Bookmarks,
        prefixes: Option<&IdPrefixIndex<'_>>,
        repo: &ReadonlyRepo,
    ) -> Self {
        let change_id = convert::change_id(commit.change_id());
        let full_length = AsRef::<str>::as_ref(&change_id).len();
        let change_id_prefix_len = match prefixes {
            Some(prefixes) => prefixes
                .shortest_change_prefix_len(repo, commit.change_id())
                .await
                .unwrap_or(full_length),
            None => full_length,
        };

        Self {
            change_id,
            change_id_prefix_len,
            commit_id: convert::commit_id(commit.id()),
            description: commit.description().to_owned(),
            authored: commit.author().timestamp.to_zoned().ok(),
            bookmarks: bookmarks.0.get(commit.id()).cloned().unwrap_or_default(),
            is_root: commit.id() == repo.store().root_commit_id(),
        }
    }
}

/// A file that a commit changes.
#[derive(Clone, Debug)]
pub struct ChangedFile {
    pub path: RepoPath,

    /// The change of the file, from its source's version if the commit copies or renames it.
    pub change: FileChange,

    /// Where the file comes from, if the commit copies or renames it.
    pub source: Option<CopySource>,
}

impl ChangedFile {
    /// Returns the change of the file at `path` from `before`, its value in the tree `from`, to `after`, its value in
    /// the tree `to`. `before` is the value at `source`'s path if the file comes from there. Returns `None` if the path
    /// holds the same file in both trees and the file doesn't come from another path, or if it holds no file in either.
    fn new(
        path: &JjRepoPath,
        before: MergedTreeValue,
        from: &MergedTree,
        after: MergedTreeValue,
        to: &MergedTree,
        source: Option<CopySource>,
        options: &ConflictMaterializeOptions,
    ) -> Option<Self> {
        let change = match (
            FileVersion::new(before, from.labels(), options),
            FileVersion::new(after, to.labels(), options),
        ) {
            (None, Some(after)) => FileChange::Added { after },
            (Some(before), None) => FileChange::Deleted { before },
            (Some(before), Some(after)) if before == after && source.is_none() => return None,
            (Some(before), Some(after)) => FileChange::Modified { before, after },
            (None, None) => return None,
        };

        Some(Self {
            path: convert::repo_path(path),
            change,
            source,
        })
    }
}

/// How a commit changes a file, and the versions of the file before and after.
#[derive(Clone, Debug)]
pub enum FileChange {
    Added { after: FileVersion },
    Deleted { before: FileVersion },
    Modified { before: FileVersion, after: FileVersion },
}

impl FileChange {
    /// The version of the file before the change, unless the change added it.
    pub fn before(&self) -> Option<&FileVersion> {
        match self {
            Self::Added { .. } => None,
            Self::Deleted { before } | Self::Modified { before, .. } => Some(before),
        }
    }

    /// The version of the file after the change, unless the change deleted it.
    pub fn after(&self) -> Option<&FileVersion> {
        match self {
            Self::Deleted { .. } => None,
            Self::Added { after } | Self::Modified { after, .. } => Some(after),
        }
    }
}

/// The local bookmarks of the commits at one operation, by commit ID.
pub(crate) struct Bookmarks(HashMap<backend::CommitId, Vec<String>>);

impl Bookmarks {
    /// Collects the local bookmarks of `view`. jj-lib's lookup of the bookmarks of one commit goes through all
    /// bookmarks, so a stack looks them up in one map.
    pub(crate) fn new(view: &View) -> Self {
        let mut bookmarks: HashMap<_, Vec<_>> = HashMap::new();
        for (name, target) in view.local_bookmarks() {
            for id in target.present_adds() {
                bookmarks.entry(id.clone()).or_default().push(name.as_str().to_owned());
            }
        }

        Self(bookmarks)
    }
}

/// The first `limit` commits of `revset` in the order of `jj log`: the commits of each branch together, descendants
/// before their ancestors, and the branch of `working_copy` first if the revset has that commit.
pub(crate) async fn in_log_order(
    revset: &dyn Revset,
    working_copy: Option<&backend::CommitId>,
    limit: usize,
) -> Result<Vec<backend::CommitId>, RevsetEvaluationError> {
    let mut graph = TopoGroupedGraph::new(revset.stream_graph(), |id| id);
    if let Some(id) = working_copy
        && revset.containing_fn()(id).await?
    {
        graph.prioritize_branch(id.clone());
    }

    graph.stream().map_ok(|(id, _edges)| id).take(limit).try_collect().await
}

/// Returns the files that differ between the trees `from` and `to`, in the order of their paths in `to`, with the
/// copies and renames of `copies`. The versions of conflicted files read with `options`.
pub(crate) async fn changed_files(
    from: &MergedTree,
    to: &MergedTree,
    copies: &CopyRecords,
    options: &ConflictMaterializeOptions,
) -> Result<Vec<ChangedFile>, BackendError> {
    from.diff_with_copies(to, &EverythingMatcher, copies)
        .map(|CopiesTreeDiffEntry { path, values }| -> Result<_, BackendError> {
            let Diff { before, after } = values?;
            let source = path.source.as_ref().map(|(source, operation)| CopySource {
                path: convert::repo_path(source),
                kind: match operation {
                    CopyOperation::Rename => CopyKind::Rename,
                    CopyOperation::Copy => CopyKind::Copy,
                },
            });
            Ok(ChangedFile::new(&path.target, before, from, after, to, source, options))
        })
        .filter_map(async |file| file.transpose())
        .try_collect()
        .await
}

/// Evaluates `expression` in `repo`, and returns the IDs of its commits.
async fn evaluate(
    expression: Arc<ResolvedRevsetExpression>,
    repo: &ReadonlyRepo,
) -> Result<Vec<backend::CommitId>, RevsetEvaluationError> {
    expression.evaluate(repo)?.stream().try_collect().await
}

/// Whether one of the `changed` paths has a file in only one of the trees `from` and `to`.
async fn adds_or_deletes(from: &MergedTree, to: &MergedTree, changed: &[RepoPathBuf]) -> Result<bool, BackendError> {
    for path in changed {
        if from.path_value(path).await?.is_absent() != to.path_value(path).await?.is_absent() {
            return Ok(true);
        }
    }

    Ok(false)
}

/// Returns the files that differ between `from` and `to`. `files` are those between `from` and an earlier version of
/// `to`, and `changed` lists the only paths at which that earlier version and `to` differ.
async fn update_files(
    files: &[ChangedFile],
    from: &MergedTree,
    to: &MergedTree,
    changed: &[RepoPathBuf],
    options: &ConflictMaterializeOptions,
) -> Result<Arc<[ChangedFile]>, BackendError> {
    let mut updates = Vec::with_capacity(changed.len());
    for path in changed {
        let before = from.path_value(path).await?;
        let after = to.path_value(path).await?;
        let file = ChangedFile::new(path, before, from, after, to, None, options);
        updates.push((convert::repo_path(path), file));
    }
    updates.sort_unstable_by(|(path, _), (other, _)| path.cmp(other));

    // Both lists are in path order, so one pass merges them.
    let mut merged = Vec::with_capacity(files.len() + updates.len());
    let mut files = files.iter().peekable();
    for (path, update) in updates {
        while let Some(file) = files.next_if(|file| file.path < path) {
            merged.push(file.clone());
        }
        files.next_if(|file| file.path == path);
        merged.extend(update);
    }
    merged.extend(files.cloned());

    Ok(merged.into())
}
