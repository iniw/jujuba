use itertools::Itertools as _;
use repo_fixture::{Commit, TestRepo};
use rstest::rstest;

use crate::{
    Range,
    test_support::{change_ids, load},
};

/// Two stacked branches on `trunk()`: `lower` with two commits, and `upper` with two commits on it. `upper` was pushed
/// before its second commit, so its remote bookmark is behind. The working-copy commit is a new commit on `trunk()`.
fn stacked_branches() -> (TestRepo, [Commit; 4]) {
    let repo = TestRepo::build_once(|| {
        let mut repo = TestRepo::init();
        let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
        repo.set_trunk(&trunk);
        let lower_1 = repo.commit(&[&trunk], "lower 1", &[]);
        let lower_2 = repo.commit(&[&lower_1], "lower 2", &[]);
        let upper_1 = repo.commit(&[&lower_2], "upper 1", &[]);
        let upper_2 = repo.commit(&[&upper_1], "upper 2", &[]);
        repo.set_bookmark("lower", &lower_2);
        repo.set_bookmark("upper", &upper_2);
        repo.set_remote_bookmark("upper", "origin", &upper_1);
        let elsewhere = repo.commit(&[&trunk], "elsewhere", &[]);
        repo.edit(&elsewhere);

        repo
    });
    let commits = ["lower 1", "lower 2", "upper 1", "upper 2"].map(|description| repo.find(description));

    (repo, commits)
}

#[rstest]
#[case::on_trunk("lower", [1, 0])]
#[case::stacked_on_a_bookmark("upper", [3, 2])]
#[tokio::test]
async fn a_branch_reaches_down_to_the_nearest_bookmark_or_trunk(#[case] name: &str, #[case] expected: [usize; 2]) {
    let (repo, commits) = stacked_branches();

    let stack = load(repo.root(), Range::branch(name)).await;

    assert_eq!(
        change_ids(&stack),
        expected.map(|index| commits[index].change_id().to_string())
    );
}

#[tokio::test]
async fn the_range_of_a_branch_follows_its_bookmark_and_is_empty_without_it() {
    let (mut repo, [_, lower_2, ..]) = stacked_branches();
    let lower_3 = repo.commit(&[&lower_2], "lower 3", &[]);
    repo.set_bookmark("lower", &lower_3);

    let stack = load(repo.root(), Range::branch("lower")).await;
    assert_eq!(stack.commits().len(), 3);

    let stack = load(repo.root(), Range::branch("missing")).await;
    assert!(stack.commits().is_empty());
}

#[tokio::test]
async fn a_branch_with_quotes_in_its_name_resolves() {
    let (mut repo, [lower_1, lower_2, ..]) = stacked_branches();
    repo.set_bookmark(r#"say-"hi"\now"#, &lower_2);

    let stack = load(repo.root(), Range::branch(r#"say-"hi"\now"#)).await;

    assert_eq!(
        change_ids(&stack),
        [&lower_2, &lower_1].map(|commit| commit.change_id().to_string())
    );
}

#[tokio::test]
async fn the_branches_are_listed_in_the_order_of_jj_log_with_their_commit_counts() {
    // Two branches whose commits were written in turns, so that the newest commit is on `first`, and the working-copy
    // commit on `second`, whose name sorts after `first`.
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    repo.set_trunk(&trunk);
    let second_1 = repo.commit(&[&trunk], "second 1", &[]);
    let first_1 = repo.commit(&[&trunk], "first 1", &[]);
    let second_2 = repo.commit(&[&second_1], "second 2", &[]);
    let first_2 = repo.commit(&[&first_1], "first 2", &[]);
    let first_3 = repo.commit(&[&first_2], "first 3", &[]);
    repo.set_bookmark("second", &second_2);
    repo.set_bookmark("first", &first_3);
    repo.set_bookmark("also-first", &first_3);
    repo.edit(&second_2);

    let branches = load(repo.root(), Range::default())
        .await
        .branches(10)
        .await
        .expect("the branches can be listed");

    let branches = branches
        .iter()
        .map(|branch| (branch.name.as_str(), branch.commit_count))
        .collect_vec();
    assert_eq!(branches, [("second", 2), ("also-first", 3), ("first", 3)]);
}
