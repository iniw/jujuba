use repo_fixture::{Commit, TestRepo};

use crate::{
    Range,
    test_support::{load, open_live, repository_changed, revset},
};

/// A trunk, and a branch of a change `parent` with a change `child` on it, which writes another file.
fn branch() -> (TestRepo, Commit, Commit, Commit) {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    repo.set_trunk(&trunk);
    let parent = repo.commit(&[&trunk], "parent", &[("a", Some("a\n"))]);
    let child = repo.commit(&[&parent], "child", &[("b", Some("b\n"))]);

    (repo, trunk, parent, child)
}

/// The range of the branch of `head`.
fn range(head: &Commit) -> Range {
    Range {
        head: revset(&[head]),
        ..Range::default()
    }
}

#[tokio::test]
async fn a_squashed_change_went_into_the_change_that_received_it() {
    let (mut repo, _trunk, parent, child) = branch();
    repo.squash(&[&child], &parent);

    let stack = load(repo.root(), range(&parent)).await;
    let found = stack
        .rewritten_into([child.change_id()])
        .await
        .expect("the lookup succeeds");

    assert_eq!(found, [(child.change_id(), parent.change_id())]);
}

#[tokio::test]
async fn a_change_on_another_branch_or_abandoned_went_nowhere() {
    let (mut repo, trunk, parent, child) = branch();
    let other = repo.commit(&[&trunk], "other", &[("c", Some("c\n"))]);
    repo.abandon(&child);

    let stack = load(repo.root(), range(&parent)).await;
    let found = stack
        .rewritten_into([other.change_id(), child.change_id()])
        .await
        .expect("the lookup succeeds");

    assert_eq!(found, []);
}

/// The second lookup reads the predecessors of the rewritten commits from the operations, and those of the commit that
/// received the change from the workspace's graph.
#[tokio::test]
async fn a_squashed_change_stays_in_the_change_that_received_it_when_the_agent_rewrites_that() {
    let (mut repo, _trunk, parent, child) = branch();
    let squashed = repo.squash(&[&child], &parent);
    let mut live = open_live(repo.root(), range(&parent)).await;
    let found = live
        .stack()
        .rewritten_into([child.change_id()])
        .await
        .expect("the lookup succeeds");
    assert_eq!(found, [(child.change_id(), parent.change_id())]);

    let rewritten = repo.rewrite(&squashed, &[("c", Some("c\n"))]);
    repo.rewrite(&rewritten, &[("d", Some("d\n"))]);
    let stack = live
        .apply(repository_changed(&[]))
        .await
        .expect("the stack loads")
        .expect("the stack changed");
    let found = stack
        .rewritten_into([child.change_id()])
        .await
        .expect("the lookup succeeds");

    assert_eq!(found, [(child.change_id(), parent.change_id())]);
}

#[tokio::test]
async fn a_file_that_the_agent_moved_since_an_older_version_is_at_its_new_path() {
    let (mut repo, _trunk, _parent, child) = branch();
    let text = "fn one() {}\nfn two() {}\nfn three() {}\n";
    let written = repo.rewrite(&child, &[("b", Some(text))]);
    let moved = repo.rewrite(&written, &[("b", None), ("c", Some(text))]);

    let stack = load(repo.root(), range(&moved)).await;
    let commit_id = model::CommitId::new(written.commit_id()).expect("the commit ID is valid");
    let moved_files = stack.moved_files(&commit_id, 0).await.expect("the trees can be read");

    let path = |path| model::RepoPath::new(path).expect("the path is valid");
    assert_eq!(moved_files, [(path("b"), path("c"))]);
}
