use itertools::Itertools as _;
use repo_fixture::TestRepo;

use crate::{Range, test_support::load};

#[tokio::test]
async fn the_workspaces_of_the_repository_are_listed_with_their_working_copy_commits() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    let first = repo.commit(&[&trunk], "first", &[]);
    let second = repo.commit(&[&trunk], "second", &[]);
    repo.edit(&first);
    // The name comes before `default`, but `jj log` shows the branch of the working-copy commit first.
    let root = repo.add_workspace("another", &second);

    let workspaces = load(repo.root(), Range::default())
        .await
        .workspaces()
        .await
        .expect("the workspaces can be listed");

    let workspaces = workspaces
        .iter()
        .map(|workspace| {
            (
                workspace.name.as_str(),
                workspace.root.as_deref(),
                workspace.working_copy.change_id.clone(),
            )
        })
        .collect_vec();
    assert_eq!(
        workspaces,
        [
            ("default", Some(repo.root()), repo.working_copy().change_id()),
            (
                "another",
                Some(root.as_path()),
                repo.working_copy_of("another").change_id()
            ),
        ]
    );
}
