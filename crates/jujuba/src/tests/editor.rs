use std::assert_matches;

use repo_fixture::TestRepo;

use super::{TestApp, support::*};
use crate::{Notice, Warning, app::OpenInEditorError};

#[tokio::test(flavor = "multi_thread")]
async fn o_opens_the_selected_line_of_the_working_copy_in_the_editor() {
    let repo = two_hunks();
    let mut app = TestApp::launch(repo.root()).await;
    let file = repo.root().join("f");

    app.keys([
        // Enter the file `f` and open it at its first line.
        "l", "j", "o",
        // Enter the second hunk and open it at its first new-side line (context line 15).
        "l", "j", "o",
    ])
    .await;
    assert_eq!(app.opened(), [(file.clone(), 1), (file.clone(), 15)]);

    app.keys([
        // Enter the hunk and move to its fourth row (removed line 18), then try to open it.
        "l", "jjj", "o",
    ])
    .await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::CantOpen(OpenInEditorError::RemovedLines)))
    );

    // Move to its fifth row (added line 18) and open it.
    app.keys(["j", "o"]).await;
    assert_eq!(app.opened(), [(file.clone(), 1), (file.clone(), 15), (file, 18)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn o_opens_a_file_of_an_earlier_commit_only_while_the_working_copy_has_the_same_version() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("f", Some("1\n"))]);
    repo.set_trunk(&trunk);
    let first = repo.commit(&[&trunk], "first", &[("f", Some("2\n")), ("g", Some("1\n"))]);
    let second = repo.commit(&[&first], "second", &[("f", Some("3\n"))]);
    repo.edit(&second);
    let mut app = TestApp::launch(repo.root()).await;

    app.keys([
        // Move to `first`, enter its files, select `g` (which matches the working copy), and open it.
        "j", "l", "jj", "o",
    ])
    .await;
    assert_eq!(app.opened(), [(repo.root().join("g"), 1)]);

    // Move up to `f` (which differs from the working copy) and try to open it.
    app.keys(["k", "o"]).await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::CantOpen(OpenInEditorError::Differs)))
    );
}

/// Ctrl-z stops the process as it does in a shell, from the panes and from a text input alike, and the app goes on
/// where it was once the shell continues it.
#[tokio::test(flavor = "multi_thread")]
async fn ctrl_z_suspends_from_the_panes_and_from_the_comment_editor() {
    let (repo, _) = three_commits();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["j"]).await;
    let selected = app.selection();

    app.keys(["<c-z>"]).await;
    assert_eq!(app.suspensions(), 1);
    assert_eq!(app.selection(), selected);

    app.keys(["cc"]).await;
    app.type_text("Draft").await;
    app.keys(["<c-z>"]).await;
    assert_eq!(app.suspensions(), 2);
    let editor = app.comment_editor().expect("the comment editor stays open");
    assert_eq!(editor.textarea.lines(), ["Draft"]);
}
