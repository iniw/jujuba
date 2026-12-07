use std::assert_matches;

use itertools::Itertools as _;
use repo_fixture::TestRepo;

use crate::{
    Range, ResolveError, Revset, RevsetError,
    test_support::{Merges, load},
};

#[tokio::test]
async fn a_revset_resolves_to_the_commits_that_it_names() {
    let mut merges = Merges::new();
    merges.repo.set_bookmark("feature", &merges.left);
    let stack = load(merges.repo.root(), merges.range()).await;

    let commits = stack
        .list_commits(&Revset::from("feature | @"), 10)
        .await
        .expect("the revset resolves");

    let mut change_ids = commits.iter().map(|commit| commit.change_id.clone()).collect_vec();
    change_ids.sort_unstable();
    let mut expected = [merges.left.change_id(), merges.top.change_id()];
    expected.sort_unstable();
    assert_eq!(change_ids, expected);
    assert!(commits.iter().any(|commit| commit.bookmarks == ["feature"]));

    assert_matches!(
        stack.list_commits(&Revset::from("no-such-bookmark"), 10).await,
        Err(ResolveError::Revset(RevsetError::Resolution(_)))
    );
}

#[tokio::test]
async fn a_revset_that_fails_to_parse_says_why_in_one_line() {
    let merges = Merges::new();
    let stack = load(merges.repo.root(), merges.range()).await;

    let error = stack
        .list_commits(&Revset::from("trunk("), 10)
        .await
        .expect_err("the revset doesn't parse");

    let message = error.to_string();
    assert!(message.ends_with("expected <argument>"), "{message}");
    assert_eq!(message.lines().count(), 1, "{message}");
}

/// Two branches on `trunk()`, whose commits were written in turns, so that the newest commits of the repository come
/// from both branches. The working-copy commit is the tip of the first branch.
fn interleaved_branches() -> (TestRepo, [repo_fixture::Commit; 4]) {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    repo.set_trunk(&trunk);
    let a1 = repo.commit(&[&trunk], "a1", &[]);
    let b1 = repo.commit(&[&trunk], "b1", &[]);
    let a2 = repo.commit(&[&a1], "a2", &[]);
    let b2 = repo.commit(&[&b1], "b2", &[]);
    repo.edit(&a2);

    (repo, [a1, b1, a2, b2])
}

#[tokio::test]
async fn a_revset_resolves_in_the_order_of_jj_log() {
    let (repo, [a1, b1, a2, b2]) = interleaved_branches();
    let stack = load(repo.root(), Range::default()).await;

    let commits = stack
        .list_commits(&Revset::from("trunk().."), 10)
        .await
        .expect("the revset resolves");

    // The branch of the working-copy commit first, and the commits of each branch together.
    let change_ids = commits.iter().map(|commit| commit.change_id.clone()).collect_vec();
    assert_eq!(
        change_ids,
        [a2.change_id(), a1.change_id(), b2.change_id(), b1.change_id()]
    );
}
