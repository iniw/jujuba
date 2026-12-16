//! Finds where the content of older commits is in the stack now: the commits of the stack that jj rewrote other changes
//! into, as `jj squash` rewrites the change that it moves into the change that receives it, and the paths that files
//! moved to since an older version of a commit.

use std::{
    collections::{HashMap, HashSet},
    mem,
    pin::pin,
    slice,
};

use futures::TryStreamExt as _;
use itertools::Itertools as _;
use jj_lib::{
    backend::{self, BackendError},
    index::IndexError,
    op_store::OpStoreError,
    op_walk,
    repo::{ReadonlyRepo, Repo as _},
};
use jujuba_model::{ChangeId, CommitId, RepoPath};

use crate::{Stack, convert, copies::tree_copies, workspace::on_blocking_thread};

#[cfg(test)]
mod tests;

impl Stack {
    /// Finds the commits of the stack that jj rewrote the changes of `changes` into: for each change that the stack
    /// doesn't have and that no visible commit of the repository has, the commits of the stack that have one of the
    /// change's commits among their predecessors, as `jj squash` records the change that it moves into another.
    /// Returns each such change with the change of each commit that it went into.
    ///
    /// jj records the predecessors of the commits that an operation writes in the operation, so the lookup walks the
    /// operations back from the stack's, until it found every change, or followed every commit of the stack back to
    /// the operation that created it. The workspace keeps the predecessors that it read, so that a later lookup only
    /// walks back to the operations that wrote the commits that are new since.
    pub async fn rewritten_into(
        &self,
        changes: impl IntoIterator<Item = ChangeId>,
    ) -> Result<Vec<(ChangeId, ChangeId)>, RewritesError> {
        let in_stack: HashSet<&ChangeId> = self.commits().iter().map(|commit| &commit.metadata.change_id).collect();
        let missing = changes
            .into_iter()
            .filter(|change| !in_stack.contains(change))
            .collect::<HashSet<_>>();
        if missing.is_empty() {
            return Ok(Vec::new());
        }

        let stack = self
            .commits()
            .iter()
            .map(|commit| (commit.recorded().id().clone(), commit.metadata.change_id.clone()))
            .collect_vec();
        let (repo, workspace) = (self.repo().clone(), self.workspace().clone());

        on_blocking_thread(move || async move {
            // The commits of the changes that no visible commit has any longer.
            let mut targets: HashMap<backend::CommitId, ChangeId> = HashMap::new();
            for change in missing {
                let id = backend::ChangeId::try_from_reverse_hex(change.as_ref()).expect("a change ID is reverse hex");
                let Some(resolved) = repo.resolve_change_id(&id).await? else {
                    continue;
                };
                if resolved.visible_with_offsets().next().is_none() {
                    targets.extend(resolved.targets.into_iter().map(|(commit, _)| (commit, change.clone())));
                }
            }

            if targets.is_empty() {
                return Ok(Vec::new());
            }

            // The walk takes the graph out of the lock, so that it holds no lock while it reads operations, and puts
            // the graph back with what it learned at the end.
            let mut graph = mem::take(&mut *workspace.predecessors().lock().expect("no thread panics with the lock"));
            let mut search = Search::new(&targets);
            for (index, (id, _)) in stack.iter().enumerate() {
                search.reach(&graph, id.clone(), index);
            }

            search.walk(&repo, &mut graph, Search::found_all).await?;
            let found = search
                .found
                .into_iter()
                .map(|(change, index)| (change, stack[index].1.clone()))
                .collect();
            workspace
                .predecessors()
                .lock()
                .expect("no thread panics with the lock")
                .extend(graph);

            Ok(found)
        })
        .await
    }

    /// Returns the files that moved from the tree of the commit `from`, such as an older version of a commit of the
    /// stack, to the tree of the commit at `index`: the path of each file in `from`, and the path in the stack's
    /// commit of the file that jj's copy tracking takes for a version of it, such as a file that the agent renamed, or
    /// one that it added and then moved.
    ///
    /// # Panics
    ///
    /// If `index` is outside the stack.
    pub async fn moved_files(&self, from: &CommitId, index: usize) -> Result<Vec<(RepoPath, RepoPath)>, BackendError> {
        let commit = &self.commits()[index];
        let (to, to_commit) = (commit.tree().clone(), commit.recorded().id().clone());
        let (repo, from) = (self.repo().clone(), convert::jj_commit_id(from));

        on_blocking_thread(move || async move {
            let store = repo.store();
            let from = store.get_commit_async(&from).await?;
            let records = tree_copies(store, &from.tree(), from.id(), &to, &to_commit)?;

            Ok(records
                .iter()
                .map(|record| (convert::repo_path(&record.source), convert::repo_path(&record.target)))
                .collect())
        })
        .await
    }
}

/// An error that prevented finding the changes that jj rewrote into a stack.
#[derive(Debug, thiserror::Error)]
pub enum RewritesError {
    #[error("Failed to look the change up in the index")]
    Index(#[from] IndexError),

    #[error("Failed to read an operation")]
    Operation(#[from] OpStoreError),
}

/// The predecessors of commits, as jj recorded them in the operations that wrote the commits, for the commits that a
/// lookup found them for. A commit without recorded predecessors, such as one that `jj new` created, has none.
///
/// A commit's predecessors never change, so the graph only grows, and a lookup only walks back through the operations
/// for the commits that the graph lacks, such as those that the agent wrote since the last lookup.
#[derive(Debug, Default)]
pub(crate) struct Predecessors(HashMap<backend::CommitId, Vec<backend::CommitId>>);

impl Predecessors {
    /// The predecessors of the commit `id`, or none if the graph doesn't know them.
    pub(crate) fn of(&self, id: &backend::CommitId) -> &[backend::CommitId] {
        self.0.get(id).map_or(&[], Vec::as_slice)
    }

    /// Adds what `other` knows, such as the graph that a walk took out of the workspace's lock and completed.
    pub(crate) fn extend(&mut self, other: Self) {
        self.0.extend(other.0);
    }
}

/// A walk from the stack's commits back through the commits that they were rewritten from, which finds the stack's
/// commits that changes missing from the stack were rewritten into, by the commits of those changes, `targets`.
pub(crate) struct Search<'a> {
    /// The commits searched for, with their changes.
    targets: &'a HashMap<backend::CommitId, ChangeId>,

    /// The changes found, each with the index of the stack's commit that it went into.
    found: HashSet<(ChangeId, usize)>,

    /// The commits reached whose predecessors the graph lacks, each with the indices of the stack's commits that they
    /// were reached from.
    unknown: HashMap<backend::CommitId, Vec<usize>>,

    /// The commits reached, each with the index of a stack's commit that it was reached from.
    seen: HashSet<(backend::CommitId, usize)>,
}

impl<'a> Search<'a> {
    /// A search for the commits `targets`, which hasn't reached any commit yet.
    pub(crate) fn new(targets: &'a HashMap<backend::CommitId, ChangeId>) -> Self {
        Self {
            targets,
            found: HashSet::new(),
            unknown: HashMap::new(),
            seen: HashSet::new(),
        }
    }

    /// Reads the predecessors that `graph` lacks of the commits that the search reached from the operations of
    /// `repo`, walking back from its operation, and follows them, until the search reached no commit whose
    /// predecessors are unknown or `is_done` says that it is done.
    ///
    /// jj records the predecessors of the commits that an operation writes in the operation, and an operation comes
    /// after those that wrote the commits that its commits were rewritten from, so one walk finds them all. A commit
    /// that no operation records the predecessors of, because the walk reached the operations before jj recorded them,
    /// has none.
    pub(crate) async fn walk(
        &mut self,
        repo: &ReadonlyRepo,
        graph: &mut Predecessors,
        is_done: impl Fn(&Self) -> bool,
    ) -> Result<(), OpStoreError> {
        let mut operations = pin!(op_walk::walk_ancestors(slice::from_ref(repo.operation())));
        while !self.unknown.is_empty() && !is_done(self) {
            let Some(operation) = operations.try_next().await? else {
                break;
            };
            if !operation.stores_commit_predecessors() {
                break;
            }

            let recorded = self
                .unknown
                .keys()
                .filter_map(|id| Some((id.clone(), operation.predecessors_for_commit(id)?)))
                .collect_vec();

            for (id, predecessors) in recorded {
                let indices = self.unknown.remove(&id).unwrap_or_default();
                graph.0.insert(id, predecessors.to_vec());

                for predecessor in predecessors {
                    for &index in &indices {
                        self.reach(graph, predecessor.clone(), index);
                    }
                }
            }
        }

        // The walk ended without finding what it looks for, so no operation records the predecessors of the commits
        // that are left.
        if !is_done(self) {
            graph.0.extend(self.unknown.drain().map(|(id, _)| (id, Vec::new())));
        }

        Ok(())
    }

    /// Follows the predecessors from `start`, the commit at `index` of the stack or a commit that it was rewritten
    /// from, as far as `graph` has them.
    pub(crate) fn reach(&mut self, graph: &Predecessors, start: backend::CommitId, index: usize) {
        let mut next = vec![start];
        while let Some(id) = next.pop() {
            if !self.seen.insert((id.clone(), index)) {
                continue;
            }

            if let Some(change) = self.targets.get(&id) {
                self.found.insert((change.clone(), index));
            }

            match graph.0.get(&id) {
                Some(predecessors) => next.extend(predecessors.iter().cloned()),
                None => self.unknown.entry(id).or_default().push(index),
            }
        }
    }

    /// Whether every change searched for went into a commit of the stack.
    fn found_all(&self) -> bool {
        let found: HashSet<&ChangeId> = self.found.iter().map(|(change, _)| change).collect();

        self.targets.values().all(|change| found.contains(change))
    }
}
