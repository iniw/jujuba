use std::{assert_matches, fs};

use crossterm::event::KeyCode;
use repo_fixture::TestRepo;
use rstest::rstest;
use tempfile::TempDir;

use super::{TestApp, support::*};
use crate::{Event, Notice, Options, ReviewRange, Warning, app::OpenInEditorError};

#[tokio::test(flavor = "multi_thread")]
async fn o_opens_the_selected_line_of_the_working_copy_in_the_editor() {
    let repo = two_hunks();
    let mut app = TestApp::launch(repo.root()).await;
    let file = repo.root().join("f");

    app.keys([
        // Enter the file `f` and open it at its first line.
        "l", "j", "o", // Enter the second hunk and open it at its first new-side line (context line 15).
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
async fn o_opens_the_selected_file_from_an_earlier_commit() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("f", Some("1\n"))]);
    repo.set_trunk(&trunk);
    let first = repo.commit(&[&trunk], "first", &[("f", Some("2\n")), ("g", Some("1\n"))]);
    let second = repo.commit(&[&first], "second", &[("f", Some("3\n")), ("g", None)]);
    repo.edit(&second);
    let state = TempDir::new().unwrap();
    let mut app = TestApp::launch_with(Options {
        review_range: ReviewRange::Range {
            base: Some("trunk()".into()),
            head: Some(first.commit_id().into()),
        },
        ..TestApp::options(repo.root(), state.path())
    })
    .await;

    // Open the first file of the commit under review, which still exists with other contents.
    app.keys(["ljo"]).await;
    assert_eq!(app.opened(), [(repo.root().join("f"), 1)]);

    app.keys(["j", "o"]).await;
    assert_eq!(app.opened(), [(repo.root().join("f"), 1)]);
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::CantOpen(OpenInEditorError::MissingFile)))
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn o_opens_a_symlink_at_the_start_of_its_target() {
    let mut repo = TestRepo::init();
    let link = repo.root().join("link");
    std::os::unix::fs::symlink("target", &link).unwrap();
    repo.write("target", "first line\n");
    repo.snapshot_working_copy();
    let mut app = TestApp::launch(repo.root()).await;

    app.keys(["ljlo"]).await;
    assert_eq!(app.opened(), [(link, 1)]);
}

#[rstest]
#[case::hunk("ljlj", "eighteen", Ok(17))]
#[case::line("ljljljjjj", "eighteen", Ok(19))]
#[case::token("ljljljjjjl", "eighteen", Ok(19))]
#[case::changed_hunk("ljlj", "rewritten", Err(OpenInEditorError::HunkMissing))]
#[case::changed_context_line("ljljl", "eighteen", Err(OpenInEditorError::LineMissing))]
#[tokio::test(flavor = "multi_thread")]
async fn o_locates_the_selection_in_the_working_copy(
    #[case] select: &str,
    #[case] changed_line: &str,
    #[case] expected: Result<u32, OpenInEditorError>,
) {
    let repo = two_hunks();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys([select]).await;
    let path = repo.root().join("f");
    fs::write(
        &path,
        format!(
            "intro\n{}",
            lines(&[(2, "two"), (15, "new context"), (18, changed_line)])
        ),
    )
    .unwrap();

    app.key_ahead(KeyCode::Char('o'));
    app.hold_events(
        |event| matches!(event, Event::StackLoaded(_)),
        |event| matches!(event, Event::OpenChecked(_)),
    )
    .await;

    match expected {
        Ok(line) => assert_eq!(app.opened(), [(path, line)]),
        Err(expected) => {
            assert!(app.opened().is_empty());
            let Some(Notice::Warning(Warning::CantOpen(actual))) = app.notice() else {
                panic!("the selection should fail to open");
            };
            assert_eq!(std::mem::discriminant(actual), std::mem::discriminant(&expected));
        }
    }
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
