use std::{collections::HashSet, ops::RangeInclusive};

use itertools::Itertools as _;
use jj_lib::{backend::BackendError, copies::CopyRecords, repo::Repo as _};

use crate::{ChangedFile, Parent, Stack, copies::tree_copies, stack::changed_files, workspace::on_blocking_thread};

#[cfg(test)]
mod tests;

impl Stack {
    /// Returns the files that the commits at `indices` in [`commits`](Self::commits) change together: the diff from
    /// the merge of their parents outside `indices` to the merge of their heads, the commits at `indices` that
    /// have no child at `indices`.
    ///
    /// `jj diff -r` starts from the parents of the roots of the selection only, and refuses a selection with a merge
    /// whose other parent isn't selected. This diff also starts from that parent, so it shows what the commits change
    /// on top of everything that they are based on. The stack lists each commit before its ancestors, so a commit that
    /// descends from one of the commits at `indices` and is an ancestor of another one lies between them, at
    /// `indices` too.
    ///
    /// # Panics
    ///
    /// If `indices` is outside the stack.
    pub async fn diff(&self, indices: RangeInclusive<usize>) -> Result<Vec<ChangedFile>, BackendError> {
        let stack = self.clone();

        on_blocking_thread(move || async move {
            let commits = &stack.commits()[indices.clone()];
            let in_range = |parent: &Parent| matches!(*parent, Parent::Stack(parent) if indices.contains(&parent));

            // The parents outside the range, the first parents of the oldest commits first.
            let mut seen = HashSet::new();
            let parents = commits
                .iter()
                .rev()
                .flat_map(|commit| commit.recorded().parent_ids().iter().zip(&commit.parents))
                .filter(|(id, parent)| !in_range(parent) && seen.insert(*id))
                .map(|(id, _)| id.clone())
                .collect_vec();

            let has_child: HashSet<usize> = commits
                .iter()
                .flat_map(|commit| &commit.parents)
                .filter_map(|parent| match *parent {
                    Parent::Stack(parent) if indices.contains(&parent) => Some(parent),
                    _ => None,
                })
                .collect();
            let heads = indices
                .clone()
                .filter(|index| !has_child.contains(index))
                .map(|index| stack.commits()[index].recorded().id().clone())
                .collect_vec();

            let store = stack.repo().store();
            let needs_snapshot_copies = commits.iter().any(|commit| {
                !commit.shows_recorded_files()
                    && commit.files.iter().any(|file| {
                        file.source.is_some() || file.change.before().is_none() || file.change.after().is_none()
                    })
            });

            // The backend looks up copies by commit ID. A snapshot can rename files that the recorded commit has
            // under their original paths, so the copy search must use the trees that the diff compares.
            let from = stack.merged_tree(parents.clone(), stack.commits()).await?;
            let to = stack.merged_tree(heads.clone(), stack.commits()).await?;
            let copies = match (needs_snapshot_copies, parents.as_slice(), heads.as_slice()) {
                (true, [parent], [head]) => {
                    let mut copies = CopyRecords::default();
                    copies.add_records(tree_copies(store, &from, parent, &to, head)?);

                    copies
                }
                _ => stack.workspace().commit_copies(store, &parents, &heads).await?,
            };

            changed_files(&from, &to, &copies, stack.workspace().conflict_options()).await
        })
        .await
    }
}
