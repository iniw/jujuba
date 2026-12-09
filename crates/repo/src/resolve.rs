use jj_lib::{backend::BackendError, repo::Repo as _};

use crate::{
    CommitMetadata, Revset, RevsetError, Stack,
    stack::{Bookmarks, in_log_order},
    workspace::on_blocking_thread,
};

#[cfg(test)]
mod tests;

impl Stack {
    /// Returns the first `limit` commits that `revset` names at the stack's operation, in the order of `jj log`, so
    /// that a picker of the range can check what the user types and show which commits it names.
    pub async fn list_commits(&self, revset: &Revset, limit: usize) -> Result<Vec<CommitMetadata>, ResolveError> {
        let stack = self.clone();
        let revset = revset.clone();

        on_blocking_thread(move || async move {
            let repo = stack.repo();
            let env = stack.workspace().revset_env(repo).await;
            let expression = revset.resolve(&env, repo).await?;
            let prefix_context = env.new_id_prefix_context();
            let prefixes = prefix_context.populate(repo.as_ref()).await.ok();
            let revset = expression.evaluate(repo.as_ref()).map_err(RevsetError::from)?;
            let working_copy = repo.view().get_wc_commit_id(stack.workspace().workspace_name());
            let ids = in_log_order(revset.as_ref(), working_copy, limit)
                .await
                .map_err(RevsetError::from)?;

            let bookmarks = Bookmarks::new(repo.view());
            let mut commits = Vec::with_capacity(ids.len());
            for id in &ids {
                let commit = repo.store().get_commit_async(id).await?;
                commits.push(CommitMetadata::new(&commit, &bookmarks, prefixes.as_ref(), repo).await);
            }

            Ok(commits)
        })
        .await
    }
}

/// An error that prevented resolving a revset at the operation of a stack.
#[derive(Debug, thiserror::Error)]
pub enum ResolveError {
    #[error(transparent)]
    Revset(#[from] RevsetError),

    #[error("Failed to read from the repository")]
    Backend(#[from] BackendError),
}
