use std::assert_matches;

use jj_lib::{
    config::{ConfigLayer, ConfigSource, StackedConfig},
    ref_name::WorkspaceName,
    settings::UserSettings,
};
use repo_fixture::TestRepo;

use crate::{Config, OpenError, Workspace, test_support::open};

#[tokio::test]
async fn a_workspace_opens_from_a_directory_inside_it() {
    let mut repo = TestRepo::init();
    let commit = repo.commit(&[&repo.root_commit()], "commit", &[("dir/a", Some("a\n"))]);
    repo.edit(&commit);

    let workspace = open(&repo.root().join("dir")).await;

    assert_eq!(workspace.root(), repo.root());
}

#[tokio::test]
async fn a_workspace_colocated_with_a_git_worktree_opens() {
    let mut repo = TestRepo::init();
    let root_commit = repo.root_commit();
    let root = repo.add_workspace("second", &root_commit);

    let workspace = open(&root).await;

    assert!(root.join(".git").is_file(), "the workspace is a Git worktree");
    assert_eq!(workspace.root(), root);
    assert_eq!(workspace.name(), "second");
    assert_eq!(workspace.repo_path(), repo.root().join(".jj").join("repo"));
}

#[tokio::test]
async fn a_repository_that_isnt_stored_in_git_doesnt_open() {
    let dir = tempfile::tempdir().expect("the temporary directory can be created");
    let mut config = StackedConfig::with_defaults();
    let mut layer = ConfigLayer::empty(ConfigSource::User);
    layer.set_value("user.name", "Test User").expect("the name is valid");
    layer
        .set_value("user.email", "test.user@example.com")
        .expect("the email is valid");
    config.add_layer(layer);
    let settings = UserSettings::from_config_and_home_dir(config, None).expect("the settings are valid");
    // jj's own "simple" backend stores the repository outside Git.
    jj_lib::workspace::Workspace::init_simple(&settings, dir.path(), WorkspaceName::DEFAULT)
        .await
        .expect("the repository can be initialized");

    let result = Workspace::open(dir.path(), Config::from_environment().with_user_config([])).await;

    assert_matches!(result, Err(OpenError::NotGit));
}
