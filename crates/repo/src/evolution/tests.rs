use itertools::Itertools as _;
use repo_fixture::TestRepo;

use crate::{
    Origin, Range, ReviewedCommit, Stack,
    test_support::{everything_changed, index_of, load, open_live, paths, repository_changed, revset},
};

/// Loads the stack whose head is `head`, which isn't the working-copy commit, so that no snapshot gets in the way.
async fn stack(repo: &TestRepo, head: &repo_fixture::Commit) -> Stack {
    load(
        repo.root(),
        Range {
            head: revset(&[head]),
            ..Range::default()
        },
    )
    .await
}

/// A repository with a trunk that holds `a` and `b`, and a change on it that writes `a`.
fn repo() -> (TestRepo, repo_fixture::Commit, repo_fixture::Commit) {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(
        &[],
        "trunk",
        &[("a", Some("1\n")), ("b", Some("1\n"))],
    );
    repo.set_trunk(&trunk);
    let change = repo.commit(&[&trunk], "change", &[("a", Some("2\n"))]);

    (repo, trunk, change)
}

/// Returns the paths of the interdiff of each evolution entry of the newest commit of `stack`.
async fn interdiffs(stack: &Stack) -> Vec<Vec<String>> {
    let mut interdiffs = Vec::new();
    for entry in stack.evolution(0, 10).await.expect("the evolution can be walked") {
        let interdiff = stack.interdiff(&entry).await.expect("the interdiff can be computed");
        interdiffs.push(paths(&interdiff.files));
    }

    interdiffs
}

#[tokio::test]
async fn the_evolution_of_a_change_rewritten_three_times_comes_newest_first() {
    let (mut repo, _trunk, first) = repo();
    let second = repo.rewrite(&first, &[("b", Some("2\n"))]);
    let third = repo.rewrite(&second, &[("c", Some("c\n"))]);
    let fourth = repo.rewrite(&third, &[("d", Some("d\n"))]);

    let stack = stack(&repo, &fourth).await;
    let evolution = stack.evolution(0, 10).await.expect("the evolution can be walked");

    let commit_ids = evolution.iter().map(|entry| entry.commit_id.to_string()).collect_vec();
    assert_eq!(
        commit_ids,
        [
            fourth.commit_id(),
            third.commit_id(),
            second.commit_id(),
            first.commit_id()
        ]
    );
    assert_eq!(evolution[0].origin, Origin::Operation("rewrite".to_owned()));
    assert_eq!(evolution[0].description, "change");

    assert_eq!(
        stack.evolution(0, 2).await.expect("the evolution can be walked").len(),
        2,
        "the limit stops the walk"
    );
}

#[tokio::test]
async fn the_interdiff_of_a_rewrite_shows_only_what_the_rewrite_changed() {
    let (mut repo, _trunk, first) = repo();
    let second = repo.rewrite(&first, &[("b", Some("2\n"))]);

    let stack = stack(&repo, &second).await;

    assert_eq!(
        interdiffs(&stack).await,
        [vec!["b"], vec!["a"]],
        "the first entry shows all the files of the change"
    );
}

#[tokio::test]
async fn the_interdiff_of_a_rebase_hides_the_changes_of_the_new_parent() {
    let (mut repo, trunk, change) = repo();
    let other = repo.commit(&[&trunk], "other", &[("b", Some("other\n"))]);
    let rebased = repo.rebase(&change, &other);
    let rebased_stack = stack(&repo, &rebased).await;
    let entries = rebased_stack
        .evolution(0, 10)
        .await
        .expect("the evolution can be walked");
    let listed = rebased_stack.changed_evolution_entries(0, entries).await;
    assert_eq!(
        listed
            .entries
            .iter()
            .map(|entry| entry.commit_id.to_string())
            .collect_vec(),
        [change.commit_id()]
    );
    let interdiff = listed
        .newest_interdiff
        .expect("the listing computed the first retained interdiff");
    assert_eq!(paths(&interdiff.files), ["a"]);

    let rewritten = repo.rewrite(&rebased, &[("c", Some("c\n"))]);

    let stack = stack(&repo, &rewritten).await;

    assert_eq!(interdiffs(&stack).await, [vec!["c"], vec![], vec!["a"]]);
}

#[tokio::test]
async fn the_evolution_of_a_squash_follows_the_destination_and_shows_what_it_moved_in() {
    let (mut repo, _trunk, destination) = repo();
    let source = repo.commit(&[&destination], "source", &[("s", Some("s\n"))]);
    let source = repo.rewrite(&source, &[("t", Some("t\n"))]);
    let squashed = repo.squash(&[&source], &destination);

    let stack = stack(&repo, &squashed).await;
    let evolution = stack.evolution(0, 10).await.expect("the evolution can be walked");

    let commit_ids = evolution.iter().map(|entry| entry.commit_id.to_string()).collect_vec();
    assert_eq!(
        commit_ids,
        [squashed.commit_id(), destination.commit_id()],
        "the source's own entries belong to another change"
    );
    assert_eq!(interdiffs(&stack).await[0], ["s", "t"]);
    assert!(stack.entry_changes_commit(0, &evolution[0]).await);
}

#[tokio::test]
async fn the_change_that_a_split_creates_shows_its_files() {
    let (mut repo, _trunk, change) = repo();
    let change = repo.rewrite(&change, &[("b", Some("2\n"))]);
    let (_first, second) = repo.split(&change, &["a"]);

    let stack = stack(&repo, &second).await;

    assert_eq!(interdiffs(&stack).await, [vec!["b"]]);
}

#[tokio::test]
async fn the_snapshot_of_the_working_copy_is_the_newest_evolution_entry() {
    let (mut repo, _trunk, change) = repo();
    repo.edit(&change);
    repo.write("b", "snapshot\n");

    let mut live = open_live(repo.root(), Range::default()).await;
    let stack = live
        .apply(everything_changed())
        .await
        .expect("the snapshot succeeds")
        .expect("the stack changed");
    let evolution = stack.evolution(0, 10).await.expect("the evolution can be walked");

    assert_eq!(evolution[0].origin, Origin::Snapshot);
    assert_eq!(evolution[0].commit_id.as_ref(), change.commit_id());
    assert_eq!(evolution[1].commit_id.as_ref(), change.commit_id());
    assert_eq!(interdiffs(&stack).await[0], ["b"]);
    // The version that the user reviews is the snapshot, which jj didn't record, rather than the commit that it amends.
    let reviewed = stack.commits()[0].to_reviewed();
    assert!(evolution[0].is_reviewed(&reviewed));
    assert!(!evolution[1].is_reviewed(&reviewed));
}

#[tokio::test]
async fn the_evolution_entries_that_a_walk_found_stay_with_their_commit_in_later_stacks() {
    let (mut repo, _trunk, change) = repo();
    let top = repo.commit(&[&change], "top", &[("t", Some("t\n"))]);
    repo.edit(&top);
    let mut live = open_live(repo.root(), Range::default()).await;
    let stack = live.stack().clone();
    stack
        .evolution(index_of(&stack, &change), 10)
        .await
        .expect("the evolution can be walked");

    repo.rewrite(&top, &[("u", Some("u\n"))]);
    let stack = live
        .apply(repository_changed(&[]))
        .await
        .expect("the notification applies")
        .expect("the stack changed");

    let found = |commit: &crate::Commit| {
        commit
            .evolution_cache()
            .0
            .lock()
            .expect("the lock isn't poisoned")
            .recorded
            .is_some()
    };
    assert!(
        found(&stack.commits()[index_of(&stack, &change)]),
        "the unchanged commit keeps its evolution"
    );
    assert!(
        !found(&stack.commits()[index_of(&stack, &top)]),
        "the rewritten commit has none yet"
    );
}

#[tokio::test]
async fn a_limit_of_no_entries_returns_none() {
    let mut repo = TestRepo::init();
    let commit = repo.commit(&[], "commit", &[("a", Some("a\n"))]);
    repo.edit(&commit);
    repo.write("a", "changed\n");
    let mut live = open_live(repo.root(), Range::default()).await;
    let stack = live
        .apply(everything_changed())
        .await
        .expect("the snapshot succeeds")
        .expect("the stack changed");

    let count = async |limit| {
        stack
            .evolution(0, limit)
            .await
            .expect("the evolution can be walked")
            .len()
    };
    assert_eq!(count(0).await, 0);
    assert_eq!(count(1).await, 1, "the snapshot is the only entry");
    assert_eq!(count(10).await, 2);
    assert_eq!(count(0).await, 0, "the cache also returns none");
}

#[tokio::test]
async fn since_review_is_the_change_from_the_reviewed_trees_to_the_current_ones() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[("a", Some("1\n"))]);
    repo.set_trunk(&trunk);
    let reviewed = repo.commit(&[&trunk], "change", &[("a", Some("2\n"))]);
    let trees = stack(&repo, &reviewed).await.commits()[0].to_reviewed();
    // The agent rebases the change, which doesn't show, and adds a file, which does.
    let new_trunk = repo.commit(&[&trunk], "new trunk", &[("t", Some("t\n"))]);
    repo.set_trunk(&new_trunk);
    let rebased = repo.rebase(&reviewed, &new_trunk);
    let rewritten = repo.rewrite(&rebased, &[("b", Some("added later\n"))]);
    let stack = stack(&repo, &rewritten).await;

    let entry = stack
        .since_review(0, &trees)
        .expect("the change has changed since the review");

    assert_eq!(entry.origin, Origin::SinceReview);
    let interdiff = stack.interdiff(&entry).await.expect("the interdiff can be computed");
    assert_eq!(paths(&interdiff.files), ["b"]);
    let current = stack.commits()[0].to_reviewed();
    assert!(
        stack.since_review(0, &current).is_none(),
        "the current version has nothing new"
    );
}

#[tokio::test]
async fn an_entry_that_only_describes_the_change_changes_its_description() {
    let (mut repo, _trunk, change) = repo();
    let described = repo.describe(&change, "change\n\nWith a body.");
    let stack = stack(&repo, &described).await;
    let evolution = stack.evolution(0, 10).await.expect("the evolution can be walked");

    let interdiff = stack
        .interdiff(&evolution[0])
        .await
        .expect("the interdiff can be computed");

    assert_eq!(interdiff.old_description, "change");
    assert_eq!(interdiff.description, "change\n\nWith a body.");
    assert!(interdiff.files.is_empty());
    assert!(stack.entry_changes_commit(0, &evolution[0]).await);
}

#[tokio::test]
async fn since_review_shows_a_new_description_of_the_reviewed_trees() {
    let (mut repo, _trunk, change) = repo();
    let reviewed = stack(&repo, &change).await.commits()[0].to_reviewed();
    let described = repo.describe(&change, "described");
    let stack = stack(&repo, &described).await;

    let entry = stack
        .since_review(0, &reviewed)
        .expect("the description changed since the review");
    let interdiff = stack.interdiff(&entry).await.expect("the interdiff can be computed");

    assert_eq!(
        (interdiff.old_description.as_str(), interdiff.description.as_str()),
        ("change", "described")
    );
    assert!(interdiff.files.is_empty());
    // The reviewed version is the entry with the reviewed description, not the newer one with the same trees.
    let evolution = stack.evolution(0, 10).await.expect("the evolution can be walked");
    assert!(!evolution[0].is_reviewed(&reviewed) && evolution[1].is_reviewed(&reviewed));
}

/// The app keeps the reviewed version in its database as its encoding, so a version decodes from its encoding, and
/// nothing else decodes, such as trees without the description.
#[tokio::test]
async fn reviewed_commits_decode_from_their_encoding_only() {
    let (repo, _trunk, change) = repo();
    let reviewed = stack(&repo, &change).await.commits()[0].to_reviewed();
    let encoded = reviewed.encode();

    assert_eq!(ReviewedCommit::decode(encoded.as_bytes()), Some(reviewed));
    let (trees, _) = encoded.split_once('\n').expect("the description follows the trees");

    for encoded in ["", " ", "ab", "ab,cd ef", "xy ef", "\nab", trees] {
        assert_eq!(ReviewedCommit::decode(encoded.as_bytes()), None, "{encoded:?}");
    }
}
