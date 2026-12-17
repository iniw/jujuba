use std::assert_matches;

use itertools::Itertools as _;
use jujuba_keymap::ListKind;
use jujuba_repo_fixture::TestRepo;
use jujuba_review::Progress;
use rstest::rstest;
use tempfile::TempDir;

use super::{PathStep, TestApp, support::*};
use crate::{
    Event, Options, ReviewRange,
    app::{Focused, Notice, Pane},
};

#[tokio::test(flavor = "multi_thread")]
async fn marks_and_comments_survive_a_restart() {
    let repo = two_files();
    let state_dir = TempDir::new().expect("the temporary directory can be created");

    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    app.keys([
        // Move from the commit to the hunk of the first file and mark it reviewed.
        "l", "j", "l", "r",
    ])
    .await;
    app.keys(["cc", "Rename it.", "<enter>"]).await;
    let app = app.restart(repo.root(), state_dir.path()).await;

    assert_eq!(app.review_progress(), Progress::known(1, 3));
    assert!(app.comments().any(|model| model.comment.body.as_ref() == "Rename it."));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_workspaces_of_a_repository_share_its_database() {
    let mut repo = two_files();
    let commit = repo.working_copy();
    let second = repo.add_workspace("second", &commit);
    let state_dir = TempDir::new().expect("the temporary directory can be created");

    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    app.keys([
        // Enter the first hunk of the commit of both files, under the second workspace's working copy, and mark it.
        "l", "j", "l", "r",
    ])
    .await;
    let app = app.restart(&second, state_dir.path()).await;

    assert_eq!(app.review_progress(), Progress::known(1, 3));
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
    let trunk = repo.commit(&[], "trunk", &[]);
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
    let mut app = TestApp::launch_in_order(options, stack_first).await;

    app.keys([
        // Enter the description, mark it (which advances to the file), and mark the file.
        "l", "rr",
    ])
    .await;

    assert_eq!(app.review_progress(), Progress::known(2, 2));
    let list = app.list();
    assert_eq!(
        (list.kind, list.head, list.items.len()),
        (ListKind::Unreviewed, None, 0)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_selects_the_commit_of_the_first_unreviewed_item() {
    let repo = stack();
    let oldest = repo.find("first: add b").change_id();
    let state_dir = TempDir::new().expect("the temporary directory can be created");

    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;

    // The stack pane has the focus, on the oldest commit, whose description comes first in review order, rather than
    // on the newest commit. The unreviewed list doesn't open, but its place is that description.
    assert_eq!(app.focused(), Focused::Pane(Pane::Stack));
    assert_eq!(app.head_path().commit.as_ref().map(|commit| &commit.id), Some(&oldest));
    let list = app.list();
    assert_eq!(
        (list.kind, list.head, list.items.len()),
        (ListKind::Unreviewed, Some(0), 4)
    );

    app.keys(["sr"]).await;
    assert_eq!(app.focused(), Focused::Pane(Pane::List));
    assert_eq!(app.head_path().commit.as_ref().map(|commit| &commit.id), Some(&oldest));
    assert_eq!(
        app.head_path().steps,
        [PathStep::Description, PathStep::Hunk { index: 0, count: 1 }]
    );
}

/// The review is all that a restart keeps, so the app starts again on the commit of the first item that is left to
/// review: neither where the user left the selection nor the newest commit.
#[tokio::test(flavor = "multi_thread")]
async fn a_restart_starts_on_the_commit_of_the_first_item_left_to_review() {
    let (repo, _) = three_commits();
    let (oldest, middle) = (repo.find("oldest").change_id(), repo.find("middle").change_id());
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    // Mark the oldest commit, which moves to the middle one, and select the oldest again.
    app.keys(["r", "j"]).await;
    assert_eq!(app.head_path().commit.as_ref().map(|commit| &commit.id), Some(&oldest));

    let app = app.restart(repo.root(), state_dir.path()).await;

    assert_eq!(app.focused(), Focused::Pane(Pane::Stack));
    assert_eq!(app.head_path().commit.as_ref().map(|commit| &commit.id), Some(&middle));
}

/// The progress of a commit that jj squashed reviewed commits into is known only once the app found the squash and
/// read the marks of the squashed commits, so the start waits for both, rather than selecting that commit as
/// unreviewed.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_after_a_squash_of_reviewed_commits_selects_the_commit_left_to_review() {
    let mut repo = series();
    let working_copy = repo.find("working copy").change_id();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    // Mark the three commits of the series, from the oldest, which leaves the working-copy commit.
    app.keys(["rrr"]).await;
    assert_eq!(app.review_progress(), Progress::known(9, 10));
    app.close().await;
    repo.squash(&[&repo.find("second"), &repo.find("third")], &repo.find("first"));

    let app = TestApp::launch_in(repo.root(), state_dir.path()).await;

    assert_eq!(app.review_progress(), Progress::known(4, 5));
    assert_eq!(
        app.head_path().commit.as_ref().map(|commit| &commit.id),
        Some(&working_copy)
    );
}

/// The user's first key ends the start, also before the first unreviewed item is known, so that the start never
/// moves a selection that the user already moved.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_before_the_first_unreviewed_item_is_known_ends_the_start() {
    let (repo, _) = three_commits();
    let newest = repo.find("newest").change_id();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::start(TestApp::options(repo.root(), state_dir.path()));
    // Without the marks, the app doesn't know which item is the first unreviewed one.
    let held = app
        .hold_events(
            |event| matches!(event, Event::ChangesLoaded(_)),
            |event| matches!(event, Event::ChangesLoaded(_)),
        )
        .await;
    assert_eq!(app.head_path().commit.as_ref().map(|commit| &commit.id), Some(&newest));

    // `l` enters the newest commit.
    app.keys_ahead("l");
    for event in held {
        app.handle(event);
    }
    app.settle().await;

    assert_eq!(app.focused(), Focused::Pane(Pane::Files));
    assert_eq!(app.head_path().commit.as_ref().map(|commit| &commit.id), Some(&newest));
}

/// A key before the stack shows ends the start too, so a list that the user opens then keeps its item selected.
#[tokio::test(flavor = "multi_thread")]
async fn a_list_opened_before_the_stack_shows_selects_its_item() {
    let repo = stack();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::start(TestApp::options(repo.root(), state_dir.path()));
    app.keys(["sr"]).await;

    assert_eq!(app.focused(), Focused::Pane(Pane::List));
    assert_eq!(
        app.head_path().steps,
        [PathStep::Description, PathStep::Hunk { index: 0, count: 1 }]
    );
}

/// A store that opens but fails to load the review keeps the review in memory, as one that fails to open, and leaves
/// the database as it was, since the app doesn't know what the database holds.
#[tokio::test(flavor = "multi_thread")]
async fn a_review_that_fails_to_load_leaves_the_database_as_it_was() {
    let repo = two_files();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    app.keys(["ljll"]).await;
    app.keys(["cc", "Before.", "<enter>"]).await;
    app.close().await;
    // Without the table of the description marks, the store opens, but the review fails to load.
    let pool = sqlx::SqlitePool::connect_with(
        sqlx::sqlite::SqliteConnectOptions::new().filename(TestApp::saved_database(state_dir.path())),
    )
    .await
    .expect("the database opens");
    sqlx::query("DROP TABLE description_marks")
        .execute(&pool)
        .await
        .expect("the table can be dropped");
    pool.close().await;

    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    assert_matches!(app.notice(), Some(Notice::Error(_)));
    assert_eq!(app.comments().count(), 0);
    app.keys(["ljll"]).await;
    app.keys(["cc", "After.", "<enter>"]).await;
    app.close().await;

    let saved = TestApp::saved_comments(state_dir.path()).await;
    assert_eq!(
        saved.iter().map(|comment| comment.body.as_ref()).collect_vec(),
        ["Before."]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn making_a_reviewed_script_executable_requires_review() {
    use std::os::unix::fs::PermissionsExt;

    let repo = one_file("script", "echo hello\n");
    let state = TempDir::new().unwrap();
    let mut app = TestApp::launch_in(repo.root(), state.path()).await;
    app.keys(["r"]).await;
    assert_eq!(app.review_progress(), Progress::known(2, 2));

    std::fs::set_permissions(repo.root().join("script"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut app = app.restart(repo.root(), state.path()).await;

    assert_eq!(app.review_progress(), Progress::known(2, 3));
    let commit = app.shown_commit().expect("commit is shown");
    let file = app.shown_file("script").expect("script is listed");
    let (_, mode) = file
        .diff
        .shape()
        .and_then(|shape| shape.mode_hunk())
        .expect("executable mode hunk is present");
    assert!(mode.is_executable());
    assert!(!app.state().is_hunk_reviewed(&commit.change, &file.path, mode.id()));
    app.keys(["ljljr"]).await;
    assert_eq!(app.review_progress(), Progress::known(3, 3));
}
