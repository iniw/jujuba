use std::{assert_matches, fs};

use crossterm::event::{Event as TerminalEvent, KeyCode, KeyEvent, KeyModifiers};
use model::{LineNumber, TextPosition};
use repo_fixture::TestRepo;
use rstest::rstest;
use tempfile::TempDir;

use super::{TestApp, support::*};
use crate::{
    Event, HostRequest, Notice, Options, ReviewRange, TextEditRequest, Warning,
    app::{OpenInEditorError, PickerRow},
};

#[rstest]
#[case::comment("ccfirst<c-j>éx<left>", "first\néx", 2, 2, ".md")]
#[case::comment_ending_in_a_blank_line("ccfirst<c-j>", "first\n", 2, 0, ".md")]
#[case::search("/éx<left>", "éx", 1, 2, ".txt")]
#[case::workspace(" wéx<left>", "éx", 1, 2, ".txt")]
#[case::branch(" Béx<left>", "éx", 1, 2, ".txt")]
#[case::base(" béx<left>", "éx", 1, 2, ".txt")]
#[case::head(" héx<left>", "éx", 1, 2, ".txt")]
#[case::empty("/", "", 1, 0, ".txt")]
#[tokio::test(flavor = "multi_thread")]
async fn ctrl_g_opens_the_focused_text_input_at_its_cursor(
    #[case] keys: &str,
    #[case] text: &str,
    #[case] line: u32,
    #[case] byte: usize,
    #[case] suffix: &'static str,
) {
    let (repo, _) = three_commits();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys([keys]).await;

    let request = open_text_editor(&mut app);
    assert_eq!(request.text, text);
    assert_eq!(request.suffix, suffix);
    assert_eq!(
        request.cursor,
        TextPosition {
            line: LineNumber::new(line),
            byte,
        }
    );

    app.handle(Event::TextEdited {
        id: request.id,
        result: Ok(text.to_owned()),
    });
    let reopened = open_text_editor(&mut app);
    assert_eq!(reopened.text, request.text);
    assert_eq!(reopened.cursor, request.cursor);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_externally_edited_query_refreshes_the_search_preview() {
    let (repo, _) = three_commits();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["/no matches"]).await;

    finish_text_edit(&mut app, "oldest");
    app.settle().await;

    let prompt = app.state().search_prompt().expect("the search prompt stays open");
    assert_eq!(prompt.query.lines(), ["oldest"]);
    assert_eq!(prompt.preview_matches().map(<[_]>::len), Some(1));
}

#[tokio::test(flavor = "multi_thread")]
async fn editing_externally_keeps_the_text_inputs_yank_buffer() {
    let (repo, _) = three_commits();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["ccabc"]).await;
    app.send_key(KeyCode::Left, KeyModifiers::SHIFT);
    app.ctrl('x').await;

    finish_text_edit(&mut app, "xy");
    app.ctrl('y').await;

    let editor = app.comment_editor().expect("the comment editor stays open");
    assert_eq!(editor.textarea.lines(), ["xyc"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_externally_edited_revset_resolves_in_the_picker() {
    let (repo, _) = three_commits();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys([" b"]).await;

    finish_text_edit(&mut app, "@- |\n@");
    app.settle().await;

    let picker = app.picker().expect("the base picker stays open");
    let (rows, _) = picker.rows();
    assert_matches!(&rows[0], PickerRow::Revset { revset, commit_count: 2, .. } if revset == "@- | @");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_edit_that_returns_after_the_input_closed_leaves_the_new_input_alone() {
    let (repo, _) = three_commits();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["ccdraft"]).await;
    let request = open_text_editor(&mut app);
    app.keys(["<esc>/oldest"]).await;

    app.handle(Event::TextEdited {
        id: request.id,
        result: Ok("edited draft".to_owned()),
    });

    let prompt = app.state().search_prompt().expect("the search prompt stays open");
    assert_eq!(prompt.query.lines(), ["oldest"]);
}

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

fn open_text_editor(app: &mut TestApp) -> TextEditRequest {
    let key = KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL);
    let requests = app.session.handle(Event::Terminal(TerminalEvent::Key(key)));
    let Ok([HostRequest::EditText(request)]) = <[HostRequest; 1]>::try_from(requests) else {
        panic!("Ctrl-G should open the focused input in the editor");
    };
    request
}

fn finish_text_edit(app: &mut TestApp, text: &str) {
    let request = open_text_editor(app);
    app.handle(Event::TextEdited {
        id: request.id,
        result: Ok(text.to_owned()),
    });
}
