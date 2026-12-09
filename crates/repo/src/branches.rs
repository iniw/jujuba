use futures::TryStreamExt as _;
use jj_lib::repo::Repo as _;

use crate::{
    CommitMetadata, Range, ResolveError, Revset, RevsetError, Stack,
    stack::{Bookmarks, in_log_order},
    workspace::on_blocking_thread,
};

#[cfg(test)]
mod tests;

impl Stack {
    /// Returns the branches of the first `limit` local bookmarks at the stack's operation, for a picker of the branch
    /// to review, in the order in which `jj log` shows the bookmarks' commits, and those of one commit in the order of
    /// their names.
    pub async fn branches(&self, limit: usize) -> Result<Vec<Branch>, ResolveError> {
        let stack = self.clone();

        on_blocking_thread(move || async move {
            let repo = stack.repo();
            let env = stack.workspace().revset_env(repo).await;
            let prefix_context = env.new_id_prefix_context();
            let prefixes = prefix_context.populate(repo.as_ref()).await.ok();
            let bookmarked = Revset::from("bookmarks()")
                .resolve(&env, repo)
                .await?
                .evaluate(repo.as_ref())
                .map_err(RevsetError::from)?;
            let working_copy = repo.view().get_wc_commit_id(stack.workspace().workspace_name());
            let ids = in_log_order(bookmarked.as_ref(), working_copy, usize::MAX)
                .await
                .map_err(RevsetError::from)?;

            let bookmarks = Bookmarks::new(repo.view());
            let mut branches = Vec::new();
            for id in &ids {
                let commit = repo.store().get_commit_async(id).await?;
                let commit = CommitMetadata::new(&commit, &bookmarks, prefixes.as_ref(), repo).await;
                // A conflicted bookmark points to several commits, the first of which lists it.
                for name in &commit.bookmarks {
                    if branches.iter().any(|branch: &Branch| branch.name == *name) {
                        continue;
                    }
                    if branches.len() == limit {
                        return Ok(branches);
                    }

                    let (base, head) = Range::branch(name)
                        .resolve(&env, repo)
                        .await
                        .map_err(|error| error.error)?;
                    let commit_count = base
                        .range(&head)
                        .evaluate(repo.as_ref())
                        .map_err(RevsetError::from)?
                        .stream()
                        .try_fold(0, async |count, _| Ok(count + 1))
                        .await
                        .map_err(RevsetError::from)?;
                    branches.push(Branch {
                        name: name.clone(),
                        commit: commit.clone(),
                        commit_count,
                    });
                }
            }

            Ok(branches)
        })
        .await
    }
}

/// A local bookmark, and the branch that it ends, as [`Range::branch`] names it.
#[derive(Clone, Debug)]
pub struct Branch {
    pub name: String,

    /// The commit that the bookmark points to.
    pub commit: CommitMetadata,

    /// The number of commits of the branch.
    pub commit_count: usize,
}
