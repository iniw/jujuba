use std::{fs, sync::Arc};

use repo_fixture::TestRepo;

use crate::{
    Config, Range, Revset, WorkingCopyFiles, Workspace,
    test_support::{change_ids, everything_changed, open_live, repository_changed},
};

#[tokio::test]
async fn a_change_that_leaves_the_repository_alone_changes_nothing() {
    let mut repo = TestRepo::init();
    let commit = repo.commit(&[&repo.root_commit()], "commit", &[]);
    repo.edit(&commit);
    let mut live = open_live(repo.root(), Range::default()).await;
    live.apply(everything_changed())
        .await
        .expect("the first snapshot succeeds");

    let stack = live
        .apply(repository_changed(&[]))
        .await
        .expect("the notification applies");

    assert!(stack.is_none(), "the stack is the same");
}

#[tokio::test]
async fn a_new_operation_loads_a_new_stack_that_keeps_the_unchanged_commits() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    repo.set_trunk(&trunk);
    let first = repo.commit(&[&trunk], "first", &[("a", Some("a\n"))]);
    let second = repo.commit(&[&first], "second", &[("b", Some("b\n"))]);
    repo.edit(&second);
    let mut live = open_live(repo.root(), Range::default()).await;
    let before = live.stack().clone();

    repo.rewrite(&second, &[("c", Some("c\n"))]);
    let after = live
        .apply(repository_changed(&[]))
        .await
        .expect("the notification applies")
        .expect("the stack changed");

    assert_eq!(after.commits()[0].files.len(), 2);
    assert!(
        Arc::ptr_eq(&after.commits()[1].files, &before.commits()[1].files),
        "the files of the unchanged commit are reused"
    );
}

#[tokio::test]
async fn a_change_of_the_config_applies_to_the_next_stack() {
    let mut repo = TestRepo::init();
    let base = repo.commit(&[&repo.root_commit()], "base", &[]);
    let top = repo.commit(&[&base], "top", &[]);
    repo.edit(&top);

    let config_dir = tempfile::tempdir().expect("the temporary directory can be created");
    let config_file = config_dir.path().join("config.toml");
    let config = Config::from_environment().with_user_config([config_file.clone()]);
    let mut live = Workspace::open(repo.root(), config)
        .await
        .expect("the workspace opens")
        .open_live(Range::default())
        .await
        .expect("the stack loads");
    assert_eq!(live.stack().commits().len(), 2, "trunk() is the root commit");

    fs::write(
        &config_file,
        "revset-aliases.'trunk()' = 'description(exact:\"base\")'\n",
    )
    .expect("the config can be written");
    let stack = live
        .apply(repository_changed(&[]))
        .await
        .expect("the notification applies")
        .expect("the stack changed");

    assert_eq!(change_ids(&stack), [top.change_id().to_string()]);
}

#[tokio::test]
async fn a_new_range_loads_after_a_change_of_the_config_failed_to_load() {
    let mut repo = TestRepo::init();
    let commit = repo.commit(&[&repo.root_commit()], "commit", &[]);
    repo.edit(&commit);

    let config_dir = tempfile::tempdir().expect("the temporary directory can be created");
    let config_file = config_dir.path().join("config.toml");
    fs::write(&config_file, "revset-aliases.'top()' = '@'\n").expect("the config can be written");
    let config = Config::from_environment().with_user_config([config_file.clone()]);
    let range = Range {
        base: Revset::from("root()"),
        head: Revset::from("top()"),
    };
    let mut live = Workspace::open(repo.root(), config)
        .await
        .expect("the workspace opens")
        .open_live(range)
        .await
        .expect("the stack loads");

    fs::write(&config_file, "revset-aliases.'top()' = 'missing'\n").expect("the config can be written");
    live.apply(repository_changed(&[]))
        .await
        .expect_err("the range doesn't resolve with the new config");
    let stack = live
        .set_range(Range {
            base: Revset::from("root()"),
            head: Revset::from("@"),
        })
        .await
        .expect("the new range loads");

    assert_eq!(change_ids(&stack), [commit.change_id().to_string()]);
}

#[tokio::test]
async fn an_operation_that_leaves_the_working_copy_alone_keeps_its_snapshot() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(&[&trunk], "commit", &[]);
    repo.edit(&commit);
    let mut live = open_live(repo.root(), Range::default()).await;
    let before = live
        .apply(everything_changed())
        .await
        .expect("the first snapshot succeeds")
        .expect("the stack changed");

    repo.set_bookmark("feature", &commit);
    let after = live
        .apply(repository_changed(&[]))
        .await
        .expect("the notification applies")
        .expect("the stack changed");

    assert_eq!(after.commits()[0].metadata.bookmarks, ["feature"]);
    let taken_at = |stack: &crate::Stack| match &stack.working_copy().expect("the working copy is in the stack").files {
        WorkingCopyFiles::Snapshot { taken_at } => taken_at.clone(),
        files => panic!("the working copy's files are a snapshot: {files:?}"),
    };
    assert_eq!(taken_at(&after), taken_at(&before), "no new snapshot was taken");
}

#[tokio::test]
async fn of_two_operation_heads_the_one_of_the_working_copy_is_loaded_without_merging_them() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(&[&trunk], "commit", &[]);
    repo.edit(&commit);
    // The newer head doesn't descend from the operation that checked out the working copy.
    repo.describe_concurrently(&commit, "concurrent");
    let op_heads = repo.root().join(".jj/repo/op_heads/heads");
    let heads = || fs::read_dir(&op_heads).expect("the heads can be listed").count();
    assert_eq!(heads(), 2);

    let live = open_live(repo.root(), Range::default()).await;

    assert_eq!(live.stack().commits()[0].metadata.description, "commit");
    assert_eq!(heads(), 2, "jujuba wrote no operation that merges the heads");
}
