use std::{collections::HashMap, path::PathBuf};

use itertools::Itertools as _;
use jj_lib::{
    backend::BackendError,
    repo::Repo as _,
    revset::{ResolvedRevsetExpression, RevsetEvaluationError},
    workspace_store::WorkspaceStoreError,
};

use crate::{
    CommitMetadata, Stack,
    stack::{Bookmarks, in_log_order},
    workspace::on_blocking_thread,
};

#[cfg(test)]
mod tests;

impl Stack {
    /// Returns the workspaces of the repository at the stack's operation, for a picker of the workspace to review, in
    /// the order in which `jj log` shows their working-copy commits, and those that share one in the order of their
    /// names.
    pub async fn workspaces(&self) -> Result<Vec<WorkspaceSummary>, WorkspacesError> {
        let repo = self.repo().clone();
        let workspace = self.workspace().clone();

        on_blocking_thread(move || async move {
            let env = workspace.revset_env(&repo).await;
            let prefix_context = env.new_id_prefix_context();
            let prefixes = prefix_context.populate(repo.as_ref()).await.ok();
            let store = repo.loader().workspace_store();
            let bookmarks = Bookmarks::new(repo.view());

            let working_copies = repo.view().wc_commit_ids();
            let ids = working_copies.values().cloned().collect();
            let revset = ResolvedRevsetExpression::commits(ids).evaluate(repo.as_ref())?;
            let working_copy = repo.view().get_wc_commit_id(workspace.workspace_name());
            let places: HashMap<_, _> = in_log_order(revset.as_ref(), working_copy, usize::MAX)
                .await?
                .into_iter()
                .enumerate()
                .map(|(place, id)| (id, place))
                .collect();

            // The working copies are in the order of their names, which a stable sort keeps among those of one commit.
            let mut working_copies = working_copies.iter().collect_vec();
            working_copies.sort_by_key(|(_, id)| places.get(*id));

            let mut workspaces = Vec::new();
            for (name, id) in working_copies {
                let commit = repo.store().get_commit_async(id).await?;
                workspaces.push(WorkspaceSummary {
                    name: name.as_str().to_owned(),
                    root: store.get_workspace_path(name)?,
                    working_copy: CommitMetadata::new(&commit, &bookmarks, prefixes.as_ref(), &repo).await,
                });
            }

            Ok(workspaces)
        })
        .await
    }
}

/// A workspace of the repository, and its working-copy commit.
#[derive(Clone, Debug)]
pub struct WorkspaceSummary {
    pub name: String,

    /// The root directory of the workspace, if jj recorded it. jj records it for the workspaces that it creates, but
    /// older versions of jj didn't.
    pub root: Option<PathBuf>,

    pub working_copy: CommitMetadata,
}

/// An error that prevented listing the workspaces of the repository.
#[derive(Debug, thiserror::Error)]
pub enum WorkspacesError {
    #[error("Failed to read the paths of the workspaces")]
    WorkspaceStore(#[from] WorkspaceStoreError),

    #[error("Failed to read from the repository")]
    Backend(#[from] BackendError),

    #[error("Failed to order the working-copy commits")]
    Revset(#[from] RevsetEvaluationError),
}
