//! Finds how the commits that jj folded into a commit of the stack made the commit's files, as when `jj squash` folds
//! the changes that it moves into the change that receives them. For each file, it finds the chain of the changes that
//! the folded commits made to it, so that the review of each step can count for the file.

use std::{
    collections::{HashMap, HashSet},
    mem,
    rc::Rc,
};

use itertools::Itertools as _;
use jj_lib::{
    backend::{self, BackendError},
    conflicts::ConflictMaterializeOptions,
    index::IndexError,
    merge::Diff,
    merged_tree::MergedTree,
    op_store::OpStoreError,
    repo::{ReadonlyRepo, Repo as _},
};
use jujuba_model::{ChangeId, RepoPath};

use crate::{
    FileChange, FileVersion, Stack, convert,
    rewrites::{Predecessors, Search},
    workspace::on_blocking_thread,
};

#[cfg(test)]
mod tests;

impl Stack {
    /// Returns the files of the commit at `index` whose change, from the commit's parents to the commit, is exactly
    /// a chain of the changes that the commit's predecessors made to them, with the steps of each chain. The
    /// predecessors are the commits that jj rewrote into the commit, as `jj evolog` lists them: the previous commit of
    /// its change, and the commits of the changes that a squash folded into it. A predecessor that leaves a file as it
    /// is takes no step in the file's chain, and a step that was itself folded from a chain has that chain too.
    ///
    /// The steps of a chain are in the order of their ancestry, parents first. The first step starts from the version
    /// of the file in the commit's parents, each next step from the version that the step before left, and the last
    /// step ends in the version of the file in the commit, all compared by content. So the files that a squash combined
    /// are left out when the squash resolved a conflict, or moved changes across commits that changed the same lines. A
    /// rewrite of a single commit keeps a file's chain only if it leaves the file's change as it was. So an agent's
    /// later edit leaves out the files that it changed, and the chain of a file that it didn't change goes back through
    /// the rewrite to the fold.
    ///
    /// A copied or renamed file is left out, and the steps compare the files at the same path. The walk reads the
    /// predecessors from the operations once, as [`rewritten_into`](Self::rewritten_into) does, and the workspace keeps
    /// them.
    ///
    /// # Panics
    ///
    /// If `index` is outside the stack.
    pub async fn folded_files(&self, index: usize) -> Result<Vec<FoldedFile>, FoldError> {
        let commit = self.commits()[index].clone();
        let (repo, workspace) = (self.repo().clone(), self.workspace().clone());

        on_blocking_thread(move || async move {
            let recorded = commit.recorded();
            let files = commit.files.iter().filter(|file| file.source.is_none()).collect_vec();

            // The walk takes the graph out of the lock, so that it holds no lock while it reads operations, and puts
            // the graph back with what it learned at the end.
            let mut graph = mem::take(&mut *workspace.predecessors().lock().expect("no thread panics with the lock"));
            let targets = HashMap::new();
            let mut search = Search::new(&targets);
            search.reach(&graph, recorded.id().clone(), 0);
            let walked = search.walk(&repo, &mut graph, |_| false).await;

            let folded = async {
                walked?;
                let mut chains = Chains::new(&repo, &graph, workspace.conflict_options(), recorded.id());
                if !chains.folded.contains(recorded.id()) {
                    return Ok(Vec::new());
                }

                // The version that the stack shows is the recorded commit, or else a snapshot of the working copy or a
                // rebase onto one, which is a rewrite of the recorded commit.
                let shown = match commit.shows_recorded_files() {
                    true => chains.version(recorded.id()).await?,
                    false => Rc::new(Version {
                        change_id: commit.metadata.change_id.clone(),
                        predecessors: vec![recorded.id().clone()],
                        parent_tree: commit.parent_tree().clone(),
                        tree: commit.tree().clone(),
                    }),
                };

                let mut folded = Vec::new();
                for file in files {
                    let change = Diff::new(file.change.before().cloned(), file.change.after().cloned());
                    let steps = chains.chain(shown.clone(), &file.path, change).await?;

                    if !steps.is_empty() {
                        folded.push(FoldedFile {
                            path: file.path.clone(),
                            steps,
                        });
                    }
                }

                Ok(folded)
            }
            .await;

            workspace
                .predecessors()
                .lock()
                .expect("no thread panics with the lock")
                .extend(graph);

            folded
        })
        .await
    }
}

/// A file of a commit of the stack whose change is a chain of the changes of commits that jj folded into the commit,
/// as [`Stack::folded_files`] finds them.
#[derive(Clone, Debug)]
pub struct FoldedFile {
    pub path: RepoPath,

    /// The steps of the chain, of which there is at least one.
    pub steps: Vec<FoldStep>,
}

/// A step of the chain of a [`FoldedFile`]: a commit that jj folded into the commit, and its change to the file.
#[derive(Clone, Debug)]
pub struct FoldStep {
    /// The change of the step's commit.
    pub change_id: ChangeId,

    /// The step's change to the file, from the version in the step's parents to the version in the step's commit.
    pub change: FileChange,

    /// The chain of the steps that jj folded into the step's commit, if the step's change to the file is one, or else
    /// none.
    pub steps: Vec<FoldStep>,
}

/// An error that prevented finding how the commits that jj folded into a commit made its files.
#[derive(Debug, thiserror::Error)]
pub enum FoldError {
    #[error("Failed to read an operation")]
    Operation(#[from] OpStoreError),

    #[error("Failed to read a folded commit")]
    Backend(#[from] BackendError),

    #[error("Failed to look a folded commit up in the index")]
    Index(#[from] IndexError),
}

/// What the chains of the files of one commit need: the predecessors of the commits, and the versions that the chains
/// read so far.
struct Chains<'a> {
    repo: &'a ReadonlyRepo,
    graph: &'a Predecessors,
    options: &'a ConflictMaterializeOptions,

    /// The commits that have, among their predecessors at any depth, a commit with several predecessors, such as one
    /// that a squash wrote. Only those commits can have a chain, so the others take no more reads.
    folded: HashSet<backend::CommitId>,

    /// The versions of the commits that the chains read, by ID.
    versions: HashMap<backend::CommitId, Rc<Version>>,

    /// The changes of the commits to the files that the chains read, by ID and path.
    changes: HashMap<(backend::CommitId, RepoPath), Diff<Option<FileVersion>>>,
}

impl<'a> Chains<'a> {
    /// The chains of the commits that `start` was rewritten from, as far as `graph` knows them.
    fn new(
        repo: &'a ReadonlyRepo,
        graph: &'a Predecessors,
        options: &'a ConflictMaterializeOptions,
        start: &backend::CommitId,
    ) -> Self {
        // The commits that `start` was rewritten from, each with the commits rewritten from it that reach it.
        let mut successors: HashMap<&backend::CommitId, Vec<&backend::CommitId>> = HashMap::new();
        let mut reached = HashSet::from([start]);
        let mut next = vec![start];
        let mut folds = Vec::new();
        while let Some(id) = next.pop() {
            let predecessors = graph.of(id);

            if predecessors.len() > 1 {
                folds.push(id);
            }

            for predecessor in predecessors {
                successors.entry(predecessor).or_default().push(id);

                if reached.insert(predecessor) {
                    next.push(predecessor);
                }
            }
        }

        let mut folded = HashSet::new();
        while let Some(id) = folds.pop() {
            if folded.insert(id.clone()) {
                folds.extend(successors.get(id).into_iter().flatten());
            }
        }

        Self {
            repo,
            graph,
            options,
            folded,
            versions: HashMap::new(),
            changes: HashMap::new(),
        }
    }

    /// The chain of the steps that make `change`, the change of `version` to the file at `path`, or none if the
    /// changes of its predecessors don't line up into it.
    async fn chain(
        &mut self,
        mut version: Rc<Version>,
        path: &RepoPath,
        change: Diff<Option<FileVersion>>,
    ) -> Result<Vec<FoldStep>, FoldError> {
        let steps = loop {
            let mut steps = Vec::new();
            let mut cursor = change.before.clone();
            for id in self.in_ancestry_order(&version.predecessors).await? {
                let step = self.change(&id, path).await?;
                if step.before == step.after {
                    continue;
                }
                if step.before != cursor {
                    return Ok(Vec::new());
                }

                cursor = step.after.clone();
                steps.push((id, step));
            }

            if steps.is_empty() || cursor != change.after {
                return Ok(Vec::new());
            }

            // A rewrite that left the file's change as it was, such as a rebase or an edit of other files, has the
            // chain of the version that it rewrote, whose step would have the same hunks and marks as this version.
            if let [(id, step)] = steps.as_slice()
                && *step == change
            {
                let rewritten = self.version(id).await?;
                if rewritten.change_id == version.change_id {
                    version = rewritten;
                    continue;
                }
            }
            break steps;
        };

        let mut chain = Vec::with_capacity(steps.len());
        for (id, step) in steps {
            let version = self.version(&id).await?;
            let steps = match self.folded.contains(&id) {
                true => Box::pin(self.chain(version.clone(), path, step.clone())).await?,
                false => Vec::new(),
            };

            let change = match (step.before, step.after) {
                (None, Some(after)) => FileChange::Added { after },
                (Some(before), None) => FileChange::Deleted { before },
                (Some(before), Some(after)) => FileChange::Modified { before, after },
                (None, None) => unreachable!("a step changes the file"),
            };
            chain.push(FoldStep {
                change_id: version.change_id.clone(),
                change,
                steps,
            });
        }

        Ok(chain)
    }

    /// `ids`, in the order of their ancestry, parents first. Commits that aren't ancestors of each other keep their
    /// order.
    async fn in_ancestry_order(&self, ids: &[backend::CommitId]) -> Result<Vec<backend::CommitId>, IndexError> {
        let mut remaining = ids.iter().unique().cloned().collect_vec();
        let mut ordered = Vec::with_capacity(remaining.len());
        while !remaining.is_empty() {
            let mut first = 0;
            'candidates: for (index, id) in remaining.iter().enumerate() {
                for other in &remaining {
                    if other != id && self.repo.index().is_ancestor(other, id).await? {
                        continue 'candidates;
                    }
                }

                first = index;
                break;
            }

            ordered.push(remaining.remove(first));
        }

        Ok(ordered)
    }

    /// The version of the commit `id`.
    async fn version(&mut self, id: &backend::CommitId) -> Result<Rc<Version>, BackendError> {
        if let Some(version) = self.versions.get(id) {
            return Ok(version.clone());
        }

        let commit = self.repo.store().get_commit_async(id).await?;
        let version = Rc::new(Version {
            change_id: convert::change_id(commit.change_id()),
            predecessors: self.graph.of(id).to_vec(),
            parent_tree: commit.parent_tree(self.repo.index()).await?,
            tree: commit.tree(),
        });
        self.versions.insert(id.clone(), version.clone());

        Ok(version)
    }

    /// The change of the commit `id` to the file at `path`.
    async fn change(
        &mut self,
        id: &backend::CommitId,
        path: &RepoPath,
    ) -> Result<Diff<Option<FileVersion>>, BackendError> {
        let key = (id.clone(), path.clone());
        if let Some(change) = self.changes.get(&key) {
            return Ok(change.clone());
        }

        let version = self.version(id).await?;
        let file = async |tree: &MergedTree| {
            let value = tree.path_value(convert::jj_repo_path(path)).await?;

            Ok::<_, BackendError>(FileVersion::new(value, tree.labels(), self.options))
        };
        let change = Diff::new(file(&version.parent_tree).await?, file(&version.tree).await?);
        self.changes.insert(key, change.clone());

        Ok(change)
    }
}

/// A version of a commit: a commit that jj recorded, or the version that the stack shows of one.
struct Version {
    change_id: ChangeId,

    /// The commits that jj rewrote into the version.
    predecessors: Vec<backend::CommitId>,

    /// The tree of the version's parents, which its changes start from.
    parent_tree: MergedTree,

    tree: MergedTree,
}
