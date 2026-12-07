use std::ops::RangeInclusive;

use repo_fixture::TestRepo;

use crate::{
    ChangedPaths, FileKind, Notification, Range, Revset, Stack,
    test_support::{Merges, contents, index_of, load, open_live, paths},
};

/// Returns the indices in `stack` from `first` to `last`, which must come in this order.
fn indices(stack: &Stack, first: &repo_fixture::Commit, last: &repo_fixture::Commit) -> RangeInclusive<usize> {
    let (first, last) = (index_of(stack, first), index_of(stack, last));
    assert!(first <= last, "{first} comes before {last}");
    first..=last
}

#[tokio::test]
async fn consecutive_commits_diff_from_the_parent_of_the_oldest_to_the_newest() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("a", Some("1\n"))]);
    repo.set_trunk(&trunk);
    let first = repo.commit(&[&trunk], "first", &[("a", Some("2\n")), ("b", Some("b\n"))]);
    let second = repo.commit(&[&first], "second", &[("b", None)]);
    repo.edit(&second);
    let stack = load(repo.root(), Range::default()).await;

    let files = stack.diff(0..=1).await.expect("the commits diff");

    assert_eq!(
        contents(stack.workspace(), &files).await,
        [("a".to_owned(), Some("1\n".to_owned()), Some("2\n".to_owned()))]
    );
}

#[tokio::test]
async fn commits_with_a_merge_diff_from_their_parents_outside_the_range() {
    let merges = Merges::new();
    let stack = load(merges.repo.root(), merges.range()).await;

    let files = stack
        .diff(indices(&stack, &merges.top, &merges.merge))
        .await
        .expect("the commits diff");
    assert_eq!(paths(&files), ["a", "shared", "t"]);
    assert_eq!(
        files[0].change.before().map(|version| version.kind()),
        Some(FileKind::Conflict),
        "the diff starts from the merge of `left` and `right`"
    );

    let files = stack
        .diff(0..=stack.commits().len() - 1)
        .await
        .expect("the commits diff");
    assert_eq!(
        paths(&files),
        ["a", "l", "shared", "t"],
        "the whole stack diffs from the trunk to the merge of its heads"
    );
}

#[tokio::test]
async fn a_diff_of_commits_sees_the_snapshot_of_the_working_copy() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("a", Some("1\n"))]);
    repo.set_trunk(&trunk);
    let other = repo.commit(&[&trunk], "other", &[("o", Some("o\n"))]);
    let working_copy = repo.commit(&[&trunk], "working copy", &[]);
    let child = repo.commit(&[&working_copy], "child", &[("c", Some("c\n"))]);
    repo.edit(&working_copy);
    repo.write("a", "2\n");

    let range = Range {
        head: Revset::from(format!("{} | {}", child.change_id(), other.change_id())),
        ..Range::default()
    };
    let mut live = open_live(repo.root(), range).await;
    let stack = live
        .apply(Notification {
            repository_changed: false,
            paths: ChangedPaths::Unknown,
        })
        .await
        .expect("the snapshot succeeds")
        .expect("the stack changed");

    let diff = async |indices| paths(&stack.diff(indices).await.expect("the commits diff"));
    assert_eq!(diff(indices(&stack, &working_copy, &working_copy)).await, ["a"]);
    assert_eq!(
        diff(indices(&stack, &child, &child)).await,
        ["c"],
        "the child starts from the snapshot"
    );
    assert_eq!(diff(indices(&stack, &child, &working_copy)).await, ["a", "c"]);
    assert_eq!(
        diff(indices(&stack, &working_copy, &other)).await,
        ["a", "o"],
        "the diff merges the snapshot with its other head"
    );
}

#[tokio::test]
async fn no_commits_change_no_files() {
    let merges = Merges::new();
    let stack = load(merges.repo.root(), merges.range()).await;

    #[expect(clippy::reversed_empty_ranges, reason = "the range holds no index")]
    let files = stack.diff(1..=0).await.expect("no commits diff");

    assert!(files.is_empty());
}
