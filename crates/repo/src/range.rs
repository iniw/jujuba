use std::{iter, sync::Arc};

use derive_more::{AsRef, Display, From};
use itertools::Itertools as _;
use jj_frontend::workspace_env::WorkspaceEnvironment;
use jj_lib::{
    repo::ReadonlyRepo,
    revset::{
        self, ResolvedRevsetExpression, RevsetDiagnostics, RevsetEvaluationError, RevsetParseError,
        RevsetResolutionError, SymbolResolver,
    },
};

/// The commits under review: `base..head` in jj's meaning, the ancestors of `head` that aren't ancestors of `base`.
///
/// The default is `trunk()..heads(@::)`: the whole branch of the working-copy commit, also when the working-copy
/// commit is an older commit of the branch, as after `jj edit`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Range {
    pub base: Revset,
    pub head: Revset,
}

impl Range {
    /// The range of the branch of the local bookmark `name`, as a pull request of the bookmark shows it: from the
    /// bookmark's commit down to its base, the nearest proper ancestors that carry a bookmark, local or tracked
    /// remote, and `trunk()`. A bookmark on such an ancestor makes the branch a pull request stacked on that bookmark's
    /// pull request. The bookmark's own remote bookmarks don't count, because a remote bookmark behind the local one
    /// only shows how far the branch was pushed.
    ///
    /// The range names the bookmarks rather than their commits, so it follows them when they move, and it is empty
    /// rather than invalid when the bookmark is gone.
    pub fn branch(name: &str) -> Self {
        let name = format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""));
        let head = format!("bookmarks(exact:{name})");

        Self {
            base: format!("heads(::{head}- & (bookmarks() | tracked_remote_bookmarks(~exact:{name})) | trunk())")
                .into(),
            head: head.into(),
        }
    }

    /// Resolves both revsets of the range, as [`Revset::resolve`] does. Returns the base and the head.
    pub(crate) async fn resolve(
        &self,
        env: &WorkspaceEnvironment,
        repo: &ReadonlyRepo,
    ) -> Result<(Arc<ResolvedRevsetExpression>, Arc<ResolvedRevsetExpression>), RangeError> {
        let resolve = async |revset: &Revset, end| {
            revset
                .resolve(env, repo)
                .await
                .map_err(|error| RangeError { end, error })
        };

        Ok((
            resolve(&self.base, RangeEnd::Base).await?,
            resolve(&self.head, RangeEnd::Head).await?,
        ))
    }
}

impl Default for Range {
    fn default() -> Self {
        Self {
            base: Revset::from("trunk()"),
            head: Revset::from("heads(@::)"),
        }
    }
}

/// A revset as the user wrote it, such as `trunk()` or `@-`.
///
/// It is only parsed when it is resolved in a workspace, because its meaning depends on the workspace's aliases. So any
/// string converts into it, and a syntax error shows when it is resolved.
#[derive(Clone, Debug, PartialEq, Eq, Hash, AsRef, Display, From)]
#[as_ref(str)]
#[from(forward)]
pub struct Revset(String);

impl Revset {
    /// Parses the revset with the aliases of `env`, and resolves the names in it against `repo`, as `jj` resolves
    /// them: a prefix of a change or commit ID only needs to be unique among the commits of `revsets.short-prefixes`,
    /// which are those that `jj log` shows by default.
    pub(crate) async fn resolve(
        &self,
        env: &WorkspaceEnvironment,
        repo: &ReadonlyRepo,
    ) -> Result<Arc<ResolvedRevsetExpression>, RevsetError> {
        let context = env.revset_parse_context();
        let expression = revset::parse(&mut RevsetDiagnostics::new(), &self.0, &context)?;
        let id_prefix_context = env.new_id_prefix_context();
        let resolver =
            SymbolResolver::new(repo, context.extensions.symbol_resolvers()).with_id_prefix_context(&id_prefix_context);

        // A revset with `at_operation()` names commits as they were at another operation, which jj evaluates against
        // the indexes of both operations. The stack only has its own operation's index, so the commits that only the
        // other operation has are left out.
        let (expression, _other_repos) = expression.resolve_user_expression(repo, &resolver).await?.into_inner();

        Ok(expression)
    }
}

/// An error in one of the two revsets of a [`Range`], which the app can show next to that revset.
#[derive(Debug, thiserror::Error)]
#[error("Invalid {end} revset")]
pub struct RangeError {
    pub end: RangeEnd,

    #[source]
    pub error: RevsetError,
}

/// One of the two revsets of a [`Range`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, strum::Display)]
#[strum(serialize_all = "lowercase")]
pub enum RangeEnd {
    Base,
    Head,
}

/// An error that prevented resolving a revset.
#[derive(Debug, thiserror::Error)]
pub enum RevsetError {
    /// The revset doesn't parse. The error says why in one line, without jj's error as its source, because jj's error
    /// displays as several lines that draw the revset and mark the place of the error, which a header can't show.
    #[error("Failed to parse the revset: {}", parse_reason(.0))]
    Parse(RevsetParseError),

    /// A name in the revset, such as a bookmark or a change ID, names no commit, or more than one.
    #[error("Failed to resolve the revset")]
    Resolution(#[from] RevsetResolutionError),

    #[error("Failed to evaluate the revset")]
    Evaluation(#[from] RevsetEvaluationError),
}

impl From<RevsetParseError> for RevsetError {
    fn from(error: RevsetParseError) -> Self {
        Self::Parse(error)
    }
}

/// Why `error` happened, in one line, such as `expected <identifier>`, and for an error in an alias, also the error in
/// the alias that it comes from.
///
/// jj keeps the reason in a pest error, which is private, and which displays the reason on the line that starts with
/// `= `, after the lines that draw the revset.
fn parse_reason(error: &RevsetParseError) -> String {
    iter::successors(Some(error), |error| error.origin())
        .map(|error| {
            error
                .to_string()
                .lines()
                .find_map(|line| line.trim_start().strip_prefix("= "))
                .map_or_else(|| error.kind().to_string(), str::to_owned)
        })
        .join(": ")
}
