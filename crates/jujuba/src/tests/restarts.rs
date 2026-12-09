use crossterm::event::KeyCode;
use crate::{Options, ReviewRange};
use repo_fixture::TestRepo;
use rstest::rstest;
use tempfile::TempDir;

use super::TestApp;

use super::support::*;

#[tokio::test(flavor = "multi_thread")]
async fn marks_comments_and_the_selection_survive_a_restart() {
    let repo = two_files();
    let state_dir = TempDir::new().expect("the temporary directory can be created");

    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    // From the commit to the hunk of the first file.
    app.keys(["ljl"]).await;
    app.keys(["r"]).await;
    write_comment(&mut app, "Rename it.").await;
    let mut app = restart(app, repo.root(), state_dir.path()).await;
    let screen = app.screen();

    assert!(screen.pane("Stack").header.contains(" 1/3 "), "{screen}");
    assert!(screen.contains("┃ Rename it."), "{screen}");
    assert!(
        screen.contains("› b.rs › hunk 1/1"),
        "the selection is where it was when the app quit:\n{screen}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_workspaces_of_a_repository_share_its_database() {
    let mut repo = two_files();
    let commit = repo.working_copy();
    let second = repo.add_workspace("second", &commit);
    let state_dir = TempDir::new().expect("the temporary directory can be created");

    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    // From the commit of both files, under the second workspace's working copy, to the hunk of the first file.
    app.keys(["jljl"]).await;
    app.keys(["r"]).await;
    let mut app = restart(app, &second, state_dir.path()).await;
    let screen = app.screen();

    assert!(
        screen.pane("Stack").header.contains(" 1/3 "),
        "the hunk that the default workspace marked is reviewed:\n{screen}"
    );
    let config_id = std::fs::read_to_string(repo.root().join(".jj").join("repo").join("config-id"))
        .expect("the app created the repository's config ID");
    let database = state_dir
        .path()
        .join("jujuba")
        .join("repos")
        .join(&config_id)
        .join("review.db");
    assert!(
        database.exists(),
        "the database is in the directory of the config ID {config_id}"
    );
}

#[rstest]
#[case::store_first(false)]
#[case::stack_first(true)]
#[tokio::test(flavor = "multi_thread")]
async fn r_marks_in_memory_when_the_store_failed_to_open(#[case] stack_first: bool) {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    repo.set_trunk(&trunk);
    // The commit isn't the working-copy commit, so that no snapshot loads the stack again.
    let commit = repo.commit(&[&trunk], "one file", &[("a.rs", Some("fn a() {}\n"))]);
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let blocked = state_dir.path().join("blocked");
    std::fs::write(&blocked, "").expect("the file can be written");
    let options = Options {
        review_range: ReviewRange::Range {
            base: Some("trunk()".into()),
            head: Some(commit.commit_id().into()),
        },
        ..TestApp::options(repo.root(), &blocked)
    };
    let mut app = launch_in_order(options, stack_first).await;

    // `l` enters the description. The first `r` marks it and goes to the file, and the second marks the file.
    app.keys(["l"]).await;
    app.keys(["rr"]).await;

    let screen = app.screen();
    assert!(screen.contains("Everything is reviewed"), "{screen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_selected_commit_the_arrangement_and_the_search_survive_a_restart() {
    let repo = stack();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;

    // The older commit, with the files pane hidden, and the list of a search on its second match, the older commit.
    app.keys(["j"]).await;
    let older = focus_path(&mut app);
    app.keys([" pf"]).await;
    app.keys(["/"]).await;
    app.type_text("add").await;
    app.key(KeyCode::Enter).await;
    app.keys(["j"]).await;
    assert!(search_place(&mut app) == "2/2", "{}", app.screen());
    let mut app = restart(app, repo.root(), state_dir.path()).await;
    app.settle().await;
    let screen = app.screen();
    assert_eq!(focus_path(&mut app), older, "{screen}");
    assert!(!screen.contains("┌ Files"), "the files pane stays hidden:\n{screen}");
    assert_eq!(search_place(&mut app), "2/2", "{screen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_draft_of_a_comment_survives_a_restart() {
    let repo = two_files();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    for (keys, body) in [("ljll", "first"), ("hhjll", "second")] {
        app.keys([keys]).await;
        write_comment(&mut app, body).await;
    }

    // The second comment of the list, then `esc` back to where the list opened, which is that comment's line. The
    // comment's new body stays a draft.
    app.keys(["scj"]).await;
    app.key(KeyCode::Esc).await;
    app.keys(["cc"]).await;
    app.type_text(" and more").await;
    let mut app = restart(app, repo.root(), state_dir.path()).await;
    app.settle().await;
    let screen = app.screen();
    assert!(screen.contains("second and more"), "the draft is open again:\n{screen}");
    app.key(KeyCode::Enter).await;
    assert!(app.screen().contains("┃ second and more"), "{}", app.screen());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_start_selects_the_commit_of_the_first_unreviewed_item() {
    let repo = stack();
    let state_dir = TempDir::new().expect("the temporary directory can be created");

    let mut app = TestApp::launch_with(Options {
        unreviewed_at_first_start: true,
        ..TestApp::options(repo.root(), state_dir.path())
    })
    .await;

    // The stack pane has the focus, on the oldest commit, whose description comes first in review order, rather than
    // on the newest commit. The unreviewed list doesn't open, but its place is that description.
    assert_eq!(focus_path(&mut app), "lwrp", "{}", app.screen());
    assert_eq!(focused_title(&mut app).as_deref(), Some("Stack"), "{}", app.screen());
    assert_eq!(
        app.screen().pane("Unreviewed").header,
        "Unreviewed · 1/4",
        "{}",
        app.screen()
    );
    app.keys(["su"]).await;
    let status = statusline(&mut app);
    assert!(
        focused_title(&mut app).as_deref() == Some("Unreviewed") && status.contains("lwrp › description"),
        "{}",
        app.screen()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_reopens_the_unreviewed_list_on_its_item_once_the_item_is_known() {
    let repo = rust_stack();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    // Each commit has its description and its hunk in the list.
    app.keys(["su"]).await;
    app.keys([&"j".repeat(15)]).await;
    assert!(statusline(&mut app).contains("src/c07.rs"), "{}", app.screen());
    let mut app = restart(app, repo.root(), state_dir.path()).await;

    let status = statusline(&mut app);
    assert!(
        focused_title(&mut app).as_deref() == Some("Unreviewed") && status.contains("src/c07.rs"),
        "{}",
        app.screen()
    );
}
