use keymap::ListKind;
use model::RepoPath;
use repo_fixture::TestRepo;
use review::Progress;
use rstest::rstest;
use tempfile::TempDir;

use super::{TestApp, support::*};
use crate::{
    Focused, Options, Pane, ReviewRange,
    models::{DiffItem, PaneModel, PathStep},
};

#[tokio::test(flavor = "multi_thread")]
async fn marks_comments_and_the_selection_survive_a_restart() {
    let repo = two_files();
    let state_dir = TempDir::new().expect("the temporary directory can be created");

    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    app.keys([
        // Move from the commit to the hunk of the first file and mark it reviewed.
        "l", "j", "l", "r",
    ])
    .await;
    app.write_comment("Rename it.").await;
    let app = app.restart(repo.root(), state_dir.path()).await;

    assert_eq!(app.review_progress(), Progress::known(1, 3));
    assert!(app.comments().any(|model| model.comment.body.as_ref() == "Rename it."));
    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("b.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_workspaces_of_a_repository_share_its_database() {
    let mut repo = two_files();
    let commit = repo.working_copy();
    let second = repo.add_workspace("second", &commit);
    let state_dir = TempDir::new().expect("the temporary directory can be created");

    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    app.keys([
        // Move to the commit of both files under the second workspace's working copy, enter its first hunk, and mark it.
        "j", "l", "j", "l", "r",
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
    let header = app.list_panel().header();
    assert_eq!((header.kind, header.head, header.len), (ListKind::Unreviewed, None, 0));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_selected_commit_the_arrangement_and_the_search_survive_a_restart() {
    let repo = stack();
    let older = repo.find("first: add b").change_id();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;

    app.keys([
        // Select the older commit.
        "j",   // Hide the files pane.
        " pf", // Search for "add", which starts at the match on the selected commit (the second match).
        "/", "add", "<enter>",
    ])
    .await;
    let header = app.list_panel().header();
    assert_eq!((header.kind, header.head, header.len), (ListKind::Search, Some(1), 2));

    let mut app = app.restart(repo.root(), state_dir.path()).await;
    app.settle().await;
    assert_eq!(app.selection().head.commit(), Some(&older));
    assert!(app.state().panes().area(Pane::Files).is_empty());
    let header = app.list_panel().header();
    assert_eq!((header.kind, header.head, header.len), (ListKind::Search, Some(1), 2));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_draft_of_a_comment_survives_a_restart() {
    let repo = two_files();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    for (keys, body) in [("ljll", "first"), ("hhjll", "second")] {
        app.keys([keys]).await;
        app.write_comment(body).await;
    }

    app.keys([
        // Move to the second comment in the list, return to its line, and start editing it.
        "sc", "j", "<esc>", "cc",
    ])
    .await;
    app.type_text(" and more").await;
    let mut app = app.restart(repo.root(), state_dir.path()).await;
    app.settle().await;
    let editor = app.comment_editor().expect("the draft is open again");
    assert_eq!(editor.textarea.lines(), ["second and more"]);

    app.keys(["<enter>"]).await;
    assert!(
        app.comments()
            .any(|model| model.comment.body.as_ref() == "second and more")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_start_selects_the_commit_of_the_first_unreviewed_item() {
    let repo = stack();
    let oldest = repo.find("first: add b").change_id();
    let state_dir = TempDir::new().expect("the temporary directory can be created");

    let mut app = TestApp::launch_with(Options {
        unreviewed_at_first_start: true,
        ..TestApp::options(repo.root(), state_dir.path())
    })
    .await;

    // The stack pane has the focus, on the oldest commit, whose description comes first in review order, rather than
    // on the newest commit. The unreviewed list doesn't open, but its place is that description.
    assert_eq!(app.selection().focused, Focused::Pane(Pane::Stack));
    assert_eq!(app.selection().head.commit(), Some(&oldest));
    let header = app.list_panel().header();
    assert_eq!(
        (header.kind, header.head, header.len),
        (ListKind::Unreviewed, Some(0), 4)
    );

    app.keys(["sr"]).await;
    assert_eq!(app.selection().focused, Focused::Pane(Pane::List));
    assert_eq!(app.selection().head.commit(), Some(&oldest));
    assert_eq!(
        app.selection().head.after_commit(),
        [PathStep::Description, PathStep::Hunk { index: 0, count: 1 }]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_reopens_the_unreviewed_list_on_its_item_once_the_item_is_known() {
    let repo = rust_stack();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    app.keys([
        // Open the unreviewed list and move past 15 items (each commit has its description and its hunk).
        "sr",
        &"j".repeat(15),
    ])
    .await;
    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("src/c07.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );
    let app = app.restart(repo.root(), state_dir.path()).await;

    assert_eq!(app.selection().focused, Focused::Pane(Pane::List));
    assert_eq!(app.list_panel().header().kind, ListKind::Unreviewed);
    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("src/c07.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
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
    assert!(app.diff_pane().lines().any(|line| matches!(line.item,
        DiffItem::HunkHeader { header, is_reviewed: Some(false), .. } if header == "Executable bit set"
    )));
    app.keys(["ljljr"]).await;
    assert_eq!(app.review_progress(), Progress::known(3, 3));
}
