use std::assert_matches;

use indoc::formatdoc;
use itertools::Itertools as _;
use jujuba_keymap::{Key, ListKind};
use jujuba_model::RepoPath;
use jujuba_repo_fixture::TestRepo;
use rstest::rstest;
use tempfile::TempDir;

use super::{TestApp, support::*};
use crate::{
    Focused, Info, Notice, Pane, Warning, YankError,
    models::PathStep,
    view::panes::{DiffItem, FilesLine, PaneModel, RowSides, SideLine, StackLine},
};

#[tokio::test(flavor = "multi_thread")]
async fn s_c_percent_c_y_c_d_yanks_the_comments_as_markdown_and_clears_them() {
    let repo = two_files();
    let change = repo.working_copy().change_id();
    let mut app = TestApp::launch(repo.root()).await;

    app.keys(["ljll", "cc", "Why not a macro?", "<enter>", "sc%cycd"]).await;

    let id: &str = change.as_ref();
    assert_eq!(
        app.yanked(),
        [formatdoc! {r#"
            # Review of {}

            ## a.rs:1

            Why not a macro?
        "#, &id[..8]}]
    );
    assert_eq!(app.comments().count(), 0);
    let list = app.list();
    assert_eq!((list.kind, list.head, list.len()), (ListKind::Comments, None, 0));
}

#[tokio::test(flavor = "multi_thread")]
async fn ce_on_the_node_of_a_comment_edits_it_and_the_comments_list_yanks_and_deletes() {
    let repo = two_files();
    let mut app = TestApp::launch(repo.root()).await;
    for (keys, body) in [("ljll", "first"), ("hhjll", "second")] {
        app.keys([keys, "cc", body, "<enter>"]).await;
    }

    // Top-level `y` and `d` aren't mapped anywhere.
    app.keys(["yd"]).await;
    assert!(app.yanked().is_empty());
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unmapped(pressed))) if *pressed == Key::char('d')
    );

    // `sc` opens the list on the first comment, `j` selects the second one, and `enter` goes to its line. `ce` there
    // edits the comment rather than adding a second one.
    app.keys(["scj<enter>ce", " and more", "<enter>"]).await;
    let bodies = app.comments().map(|model| model.comment.body.as_ref()).collect_vec();
    assert_eq!(bodies, ["first", "second and more"]);

    // Saving a blank comment cancels the edit, as `esc` does, rather than deleting the comment.
    app.keys(["sck<enter>ce<bs><bs><bs><bs><bs><enter>"]).await;
    let bodies = app.comments().map(|model| model.comment.body.as_ref()).collect_vec();
    assert_eq!(bodies, ["first", "second and more"]);
    // `cy` yanks the selected comment, and `cd` deletes it.
    app.keys(["scjcy"]).await;
    assert!(
        app.yanked()
            .iter()
            .exactly_one()
            .is_ok_and(|yanked| yanked.contains("second and more") && !yanked.contains("first")),
        "{:?}",
        app.yanked()
    );
    app.keys(["cd"]).await;
    let bodies = app.comments().map(|model| model.comment.body.as_ref()).collect_vec();
    assert_eq!(bodies, ["first"]);
    assert_eq!(app.selection().focused, Focused::Pane(Pane::List));
    assert_eq!(app.list().kind, ListKind::Comments);
}

/// `ce` in the comments list opens the comment editor on the selected comment, keeps the list open after saving,
/// reopens a yanked comment, and warns when the list is empty.
#[tokio::test(flavor = "multi_thread")]
async fn ce_in_the_comments_list_edits_the_selected_comment() {
    let repo = two_files();
    let mut app = TestApp::launch(repo.root()).await;

    // On an empty comments list, `ce` warns that there are no comments.
    app.keys(["scce"]).await;
    assert_matches!(app.notice(), Some(Notice::Warning(Warning::NoComments)));
    assert!(app.comment_editor().is_none());

    // Write a comment, edit it from the comments list, then yank it and reopen it via `ce`.
    app.keys(["<esc>ljll", "cc", "first", "<enter>", "scce", " edited", "<enter>"])
        .await;
    assert_eq!(
        app.comments().map(|model| model.comment.body.as_ref()).collect_vec(),
        ["first edited"]
    );
    assert_eq!(app.selection().focused, Focused::Pane(Pane::List));
    assert_eq!(app.list().kind, ListKind::Comments);

    app.keys(["cyce", " again", "<enter>"]).await;
    let comment = app.comments().exactly_one().ok().expect("one comment");
    assert_eq!(comment.comment.body.as_ref(), "first edited again");
    assert!(!comment.comment.yanked);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_comment_on_a_token_shows_under_its_line_and_marks_the_token() {
    let repo = two_files();
    let mut app = TestApp::launch(repo.root()).await;

    // From the commit to the line of `a.rs`, and its third token, the name `a`.
    app.keys(["ljllljj", "cc", "Name it after what it does.", "<enter>"])
        .await;

    let lines = app.diff_pane().visible().map(|(_, line)| line).collect_vec();
    let row = lines
        .iter()
        .position(|line| {
            matches!(
                &line.item,
                DiffItem::Rows {
                    sides: RowSides::Inline(side),
                    ..
                } if matches!(&side.line, SideLine::Text(text) if text.text == "fn a() {}")
            )
        })
        .expect("the diff shows `fn a() {}`");
    assert_matches!(
        &lines[row + 1].item,
        DiffItem::Comment { comment, .. } if comment.comment.body.as_ref() == "Name it after what it does."
    );
    let DiffItem::Rows {
        sides: RowSides::Inline(side),
        ..
    } = &lines[row].item
    else {
        panic!("expected inline row");
    };
    let SideLine::Text(text) = &side.line else {
        panic!("expected text line");
    };
    assert_eq!(text.commented, std::slice::from_ref(&(3..4)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_comment_on_tokens_of_two_lines_shows_under_the_second_and_marks_the_text_between() {
    let repo = one_file("r.rs", "let x = 1;\nlet y = 2;\n");
    let mut app = TestApp::launch(repo.root()).await;

    // From the commit to the first line of `r.rs` and its token `x`, and in extend mode to the next line and its token
    // `y`.
    app.keys(["ljllljjvhjljj", "cc", "Swap these.", "<enter>"]).await;

    let lines = app.diff_pane().visible().map(|(_, line)| line).collect_vec();
    let second = lines
        .iter()
        .position(|line| {
            matches!(
                &line.item,
                DiffItem::Rows {
                    sides: RowSides::Inline(side),
                    ..
                } if matches!(&side.line, SideLine::Text(text) if text.text == "let y = 2;")
            )
        })
        .expect("the diff shows `let y = 2;`");
    assert_matches!(
        &lines[second + 1].item,
        DiffItem::Comment { comment, .. } if comment.comment.body.as_ref() == "Swap these."
    );
    let text_of = |wanted: &str| {
        lines
            .iter()
            .find_map(|line| match &line.item {
                DiffItem::Rows {
                    sides: RowSides::Inline(side),
                    ..
                } => match &side.line {
                    SideLine::Text(text) if text.text == wanted => Some(text),
                    _ => None,
                },
                _ => None,
            })
            .expect("line is visible")
    };
    assert_eq!(text_of("let x = 1;").commented, std::slice::from_ref(&(4..10)));
    assert_eq!(text_of("let y = 2;").commented, std::slice::from_ref(&(0..5)));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_markdown_of_a_comment_on_a_token_names_its_line_and_column() {
    let repo = two_files();
    let change = repo.working_copy().change_id();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["ljllljj", "cc", "Name it after what it does.", "<enter>"])
        .await;

    app.keys(["sc%cy"]).await;

    let id: &str = change.as_ref();
    assert_eq!(
        app.yanked(),
        [formatdoc! {r#"
            # Review of {}

            ## a.rs:1:4

            Name it after what it does.
        "#, &id[..8]}]
    );
}

/// A click on the head of a selection of several files selects that file alone, without moving the position, and the
/// comment editor then opens right under the file's row rather than under the last file of the earlier selection.
#[tokio::test(flavor = "multi_thread")]
async fn the_comment_editor_opens_under_the_one_file_that_a_click_selects_from_several() {
    let repo = three_files();
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(160, 26);
    // The files from `a.rs` to `c.rs`, with the position on `a.rs`.
    app.keys(["ljjjvkk<esc>"]).await;
    app.click_on("0/1┊ a.rs").await;
    app.keys(["cc"]).await;

    let screen = app.screen().to_string();
    let rows = screen.lines().collect_vec();
    let editor = rows.iter().position(|row| row.contains("┌ Comment"));
    let file = rows.iter().position(|row| row.contains("0/1┊ a.rs"));
    let (Some(editor), Some(file)) = (editor, file) else {
        panic!("the editor and the file both show:\n{screen}");
    };
    assert_eq!(file + 1, editor, "{screen}");
}

/// A comment on a range holds each line or commit of the range, so on the middle one of a comment on three lines or
/// on three commits, `ce` edits it and `cd` deletes it. `keys` go to the first of the three.
#[rstest]
#[case::on_lines(one_file("f", &ten_lines("f")), "ljlljj")]
#[case::on_commits(three_commits().0, "kk")]
#[tokio::test(flavor = "multi_thread")]
async fn ce_and_cd_inside_a_range_act_on_the_comment_on_the_range(#[case] repo: TestRepo, #[case] keys: &str) {
    let mut app = TestApp::launch(repo.root()).await;
    app.keys([
        // Move to the starting line or commit and extend to three.
        keys, "vjj",
    ])
    .await;
    app.keys(["cc", "On the three.", "<enter>"]).await;
    // Out of extend mode, `k` moves from the head, the third line or commit, to the second one.
    app.keys(["vkce"]).await;
    let editor = app.comment_editor().expect("the comment editor is open");
    assert_eq!(editor.textarea.lines(), ["On the three."]);

    app.keys(["<esc>cd"]).await;
    assert_matches!(app.notice(), Some(Notice::Info(Info::Deleted(1))));
    assert_eq!(app.comments().count(), 0);
}

/// `cy` yanks the comments that repeated presses of `cd` delete, and marks them yanked. On a line, they are the comments
/// on the line, on its token and on its hunk, but not the one on another line, nor the one on the file, which is at a
/// level that the diff pane doesn't show. In the files pane, which shows one level, it is only the comment on the file.
#[rstest]
#[case::on_a_line("k", &["On line 3.", "On a token.", "On the hunk."])]
#[case::on_a_file("hh", &["On the file."])]
#[tokio::test(flavor = "multi_thread")]
async fn cy_yanks_the_comments_that_cd_deletes_one_per_press(#[case] keys: &str, #[case] reached: &[&str]) {
    let repo = one_file("f", &ten_lines("f"));
    let mut app = TestApp::launch(repo.root()).await;
    app.keys([
        "lj",
        "cc",
        "On the file.",
        "<enter>",
        "l",
        "cc",
        "On the hunk.",
        "<enter>",
    ])
    .await;
    // The line 3, and its first token.
    app.keys([
        "ljj",
        "cc",
        "On line 3.",
        "<enter>",
        "l",
        "cc",
        "On a token.",
        "<enter>",
    ])
    .await;
    // The line 4.
    app.keys(["hj", "cc", "On line 4.", "<enter>"]).await;
    let all = [
        "On the file.",
        "On the hunk.",
        "On line 3.",
        "On a token.",
        "On line 4.",
    ];

    app.keys([keys, "cy"]).await;

    assert!(
        app.yanked()
            .iter()
            .exactly_one()
            .is_ok_and(|yanked| { all.iter().all(|body| yanked.contains(body) == reached.contains(body)) }),
        "{:?}",
        app.yanked()
    );
    let yanked = app
        .comments()
        .filter(|model| model.comment.yanked)
        .map(|model| model.comment.body.as_ref())
        .collect_vec();
    assert!(
        all.iter().all(|body| yanked.contains(body) == reached.contains(body)),
        "{yanked:?}"
    );

    for _ in reached {
        app.keys(["cd"]).await;
        assert_matches!(app.notice(), Some(Notice::Info(Info::Deleted(1))));
    }

    app.keys(["cd"]).await;
    assert_matches!(app.notice(), Some(Notice::Warning(Warning::NoComments)));
    let remaining = app.comments().map(|model| model.comment.body.as_ref()).collect_vec();
    assert!(
        all.iter()
            .all(|body| remaining.contains(body) != reached.contains(body)),
        "{remaining:?}"
    );
}

/// A yank sends the comments once a clipboard took them: the system's, or else, as far as the app can tell, the
/// terminal's, which takes them over SSH.
#[rstest]
#[case::terminal_only(false)]
#[case::no_clipboard(true)]
#[tokio::test(flavor = "multi_thread")]
async fn a_yank_sends_the_comments_only_when_a_clipboard_took_them(#[case] terminal_fails: bool) {
    let repo = two_files();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["ljll", "cc", "Send me later.", "<enter>"]).await;
    app.set_clipboard(move |_| {
        let system = "clipboard not supported".into();

        Err(if terminal_fails {
            YankError::Failed {
                terminal: std::io::Error::other("the terminal is gone"),
                system,
            }
        } else {
            YankError::TerminalOnly(system)
        })
    });

    app.keys(["sccy"]).await;

    assert_eq!(
        app.comments().next().map(|model| model.comment.yanked),
        Some(!terminal_fails)
    );
    let expected = if terminal_fails {
        "Failed to put the text on a clipboard"
    } else {
        "only the terminal's has the text"
    };
    assert!(
        app.notice().is_some_and(|notice| notice.to_string().contains(expected)),
        "{:?}",
        app.notice()
    );
}

#[rstest]
#[case::both_succeed(true, true)]
#[case::first_fails(false, true)]
#[case::second_fails(true, false)]
#[tokio::test(flavor = "multi_thread")]
async fn each_yank_result_applies_to_its_own_comments(#[case] first_succeeds: bool, #[case] second_succeeds: bool) {
    use crossterm::event::{Event as TerminalEvent, KeyCode, KeyEvent, KeyModifiers};

    let repo = one_file("f", &ten_lines("f"));
    let mut app = TestApp::launch(repo.root()).await;
    app.keys([
        "ljlljj",
        "cc",
        "First comment.",
        "<enter>",
        "j",
        "cc",
        "Second comment.",
        "<enter>",
        "sczg<esc>",
    ])
    .await;
    let yank = |app: &mut TestApp| {
        app.session
            .handle(crate::Event::Terminal(TerminalEvent::Key(KeyEvent::new(
                KeyCode::Char('c'),
                KeyModifiers::NONE,
            ))));
        app.session
            .handle(crate::Event::Terminal(TerminalEvent::Key(KeyEvent::new(
                KeyCode::Char('y'),
                KeyModifiers::NONE,
            ))))
    };
    let check_yank = |requests: Vec<crate::HostRequest>, expected| {
        let [crate::HostRequest::Yank(text)] = requests.as_slice() else {
            panic!("Expected one clipboard request");
        };
        assert!(text.contains(expected), "{text}");
    };
    check_yank(yank(&mut app), "First comment.");
    app.keys(["j"]).await;
    assert!(yank(&mut app).is_empty());
    let yanked = |succeeded: bool| {
        crate::Event::Yanked(succeeded.then_some(()).ok_or_else(|| YankError::Failed {
            terminal: std::io::Error::other("the terminal is gone"),
            system: "clipboard not supported".into(),
        }))
    };
    let requests = app.session.handle(yanked(first_succeeds));
    check_yank(requests, "Second comment.");
    app.handle(yanked(second_succeeds));

    let statuses = app
        .comments()
        .map(|model| (model.comment.body.as_ref(), model.comment.yanked))
        .sorted_unstable()
        .collect_vec();
    assert_eq!(
        statuses,
        [("First comment.", first_succeeds), ("Second comment.", second_succeeds)]
    );
}

#[rstest]
#[case::before_saving(true)]
#[case::after_saving(false)]
#[tokio::test(flavor = "multi_thread")]
async fn a_yank_does_not_send_an_edit_that_it_did_not_copy(#[case] before_saving: bool) {
    use crossterm::event::{Event as TerminalEvent, KeyCode, KeyEvent, KeyModifiers};

    let repo = two_files();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["ljll", "cc", "Original", "<enter>", "sc"]).await;
    app.session
        .handle(crate::Event::Terminal(TerminalEvent::Key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::NONE,
        ))));
    let requests = app
        .session
        .handle(crate::Event::Terminal(TerminalEvent::Key(KeyEvent::new(
            KeyCode::Char('y'),
            KeyModifiers::NONE,
        ))));
    assert_matches!(requests.as_slice(), [crate::HostRequest::Yank(text)] if text.contains("Original"));

    app.keys(["ce", " edited"]).await;

    if before_saving {
        app.handle(crate::Event::Yanked(Ok(())));
    }

    app.keys(["<enter>"]).await;

    if !before_saving {
        app.handle(crate::Event::Yanked(Ok(())));
    }

    let comment = app.comments().exactly_one().ok().expect("one comment").comment;
    assert_eq!(comment.body.as_ref(), "Original edited");
    assert!(!comment.yanked);
}

/// A `cy` on comments that an earlier `cy` yanked yanks them again and changes nothing else: the comments stay yanked
/// in the list and under their lines, the list stays on them, and one `u` still reopens them.
#[tokio::test(flavor = "multi_thread")]
async fn repeated_cy_changes_nothing_after_the_first() {
    let repo = two_files();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys([
        "lj",
        "cc",
        "On the file.",
        "<enter>",
        "ll",
        "cc",
        "On the line.",
        "<enter>",
        "sccy",
    ])
    .await;
    let first_selection = app.selection();
    let first_header = {
        let list = app.list();

        (list.kind, list.head, list.len())
    };

    app.keys(["cycycy"]).await;

    assert!(
        app.yanked().len() == 4
            && app
                .yanked()
                .iter()
                .all(|yanked| yanked.contains("On the file.") && !yanked.contains("On the line.")),
        "{:?}",
        app.yanked()
    );
    assert_eq!(app.selection(), first_selection);
    let list = app.list();
    assert_eq!((list.kind, list.head, list.len()), first_header);
    assert!(
        app.comments()
            .any(|model| model.comment.body.as_ref() == "On the file." && model.comment.yanked)
    );

    // The repeated yanks recorded nothing to undo, so the second `u` undoes writing the comment on the line.
    app.keys(["u"]).await;
    assert_matches!(
        app.notice(),
        Some(Notice::Info(Info::Undid(summary))) if summary == "marking 1 comment yanked"
    );
    assert!(
        app.comments()
            .any(|model| model.comment.body.as_ref() == "On the file." && !model.comment.yanked)
    );
    app.keys(["u"]).await;
    assert!(
        app.comments()
            .all(|model| model.comment.body.as_ref() != "On the line.")
    );
}

/// An entry without text to comment on only has comments on it as a whole: a commit without a description on the
/// commit, which shows under the commit's row in the stack pane, and an empty file on the file. So at any level inside
/// such an entry, `ce` edits the comment that `cc` wrote there, `cy` yanks it and `cd` deletes it.
#[rstest]
#[case::empty_description_in_the_files_pane("l")]
#[case::empty_description_in_the_diff_pane("ll")]
#[case::line_of_an_empty_description("lll")]
#[case::empty_file_in_the_files_pane("lj")]
#[case::empty_file_in_the_diff_pane("ljl")]
#[case::row_of_an_empty_file("ljll")]
#[tokio::test(flavor = "multi_thread")]
async fn ce_inside_an_entry_without_text_opens_the_comment_that_cc_wrote_there(#[case] select: &str) {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(&[&trunk], "", &[("empty", Some(""))]);
    repo.edit(&commit);
    let mut app = TestApp::launch(repo.root()).await;
    app.keys([select, "cc", "On it.", "<enter>"]).await;

    app.keys(["ce"]).await;
    let editor = app.comment_editor().expect("the comment editor is open");
    assert_eq!(editor.textarea.lines(), ["On it."]);
    app.keys(["<esc>cy"]).await;
    assert!(
        app.yanked().len() == 1 && app.yanked()[0].contains("On it."),
        "{:?}",
        app.yanked()
    );

    app.keys(["cd"]).await;
    assert_matches!(app.notice(), Some(Notice::Info(Info::Deleted(1))));
    assert_eq!(app.comments().count(), 0);
}

/// A comment on a commit shows in the stack pane, under the commit's row, and one on a file in the files pane, under
/// the file's row, not in the diff pane.
#[tokio::test(flavor = "multi_thread")]
async fn a_comment_on_a_commit_or_a_file_shows_under_its_row() {
    let repo = two_files();
    let mut app = TestApp::launch(repo.root()).await;

    app.keys([
        "cc",
        "Split this commit.",
        "<enter>",
        "lj",
        "cc",
        "Rename this file.",
        "<enter>",
    ])
    .await;

    let stack_lines = app.stack_pane().visible().map(|(_, line)| line).collect_vec();
    assert_matches!(&stack_lines[0], StackLine::Commit { title: "two files", .. });
    assert_matches!(
        &stack_lines[1],
        StackLine::Comment { comment, .. } if comment.comment.body.as_ref() == "Split this commit."
    );
    let files_lines = app.files_pane().visible().map(|(_, line)| line).collect_vec();
    let file_row = files_lines
        .iter()
        .position(|line| matches!(line, FilesLine::File { path, .. } if path.as_ref() == "a.rs"))
        .expect("a.rs is listed");
    assert_matches!(
        &files_lines[file_row + 1],
        FilesLine::Comment { comment, .. } if comment.comment.body.as_ref() == "Rename this file."
    );
    assert!(
        app.diff_pane()
            .visible()
            .all(|(_, line)| !matches!(line.item, DiffItem::Comment { .. }))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn cc_on_a_folder_writes_a_comment_on_it_that_survives_a_restart() {
    let repo = folders();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    app.keys(["ljjj", "cc", "Split this module.", "<enter>"]).await;
    let mut app = app.restart(repo.root(), state_dir.path()).await;

    // The comment shows under the folder's row, and the comments list selects the folder.
    let files_lines = app.files_pane().visible().map(|(_, line)| line).collect_vec();
    let folder_row = files_lines
        .iter()
        .position(|line| matches!(line, FilesLine::Folder { path, .. } if path.as_ref() == "src/a"))
        .expect("src/a is listed");
    assert_matches!(
        &files_lines[folder_row + 1],
        FilesLine::Comment { comment, .. } if comment.comment.body.as_ref() == "Split this module."
    );
    app.keys(["sc"]).await;
    assert_eq!(
        app.selection().head.after_commit(),
        [PathStep::Folder(RepoPath::new("src/a"))]
    );
    app.keys(["cy"]).await;
    assert!(
        app.yanked()
            .last()
            .is_some_and(|markdown| markdown.contains("## src/a/\n\nSplit this module.")),
        "{:?}",
        app.yanked()
    );

    // `ce` on the folder opens its comment to edit and reopen it.
    app.keys(["<esc>ce"]).await;
    let editor = app.comment_editor().expect("the comment editor is open");
    assert!(editor.reopens());
    assert_eq!(editor.place, "src/a/");
    assert_eq!(editor.textarea.lines(), ["Split this module."]);
}

#[rstest]
#[case::files("ljvj", false)]
#[case::hunks("ljvjl", true)]
#[tokio::test(flavor = "multi_thread")]
async fn one_comment_on_two_files_survives_restart_and_yanks_once(#[case] select: &str, #[case] text: bool) {
    let repo = two_files();
    let state = tempfile::TempDir::new().unwrap();
    let mut app = TestApp::launch_in(repo.root(), state.path()).await;
    app.keys([select]).await;
    if text {
        app.keys(["vjj"]).await;
    }
    app.keys(["cc", "Use the same default in both places.", "<enter>"])
        .await;
    assert_eq!(app.comments().count(), 1);
    assert_eq!(app.comments().next().unwrap().comment.targets.len(), 2);

    app = app.restart(repo.root(), state.path()).await;
    app.keys(["sccy"]).await;
    let [yanked] = app.yanked() else {
        panic!("expected one yank")
    };
    assert!(yanked.contains("## Comment on 2 locations"), "{yanked}");
    for path in ["a.rs", "b.rs"] {
        let location = if text {
            format!("- {path}:1")
        } else {
            format!("- {path}")
        };
        assert!(yanked.contains(&location), "{yanked}");
    }
    assert_eq!(yanked.matches("Use the same default in both places.").count(), 1);

    // The selection can reach the comment from either path but the list has one item.
    assert_eq!(app.list().len(), 1);
    app.keys(["cd"]).await;
    assert_eq!(app.comments().count(), 0);
    app.keys(["u"]).await;
    assert_eq!(app.comments().next().unwrap().comment.targets.len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_files_range_includes_every_file_under_its_folded_endpoint() {
    let repo = folders();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys([
        "ljjj<bs>jvk",
        "cc",
        "Use the same names across these files.",
        "<enter>",
        "sccy",
    ])
    .await;

    let yanked = app.yanked().last().unwrap();
    for path in ["src/a/x.rs", "src/a/y.rs", "src/b.rs"] {
        assert!(yanked.contains(&format!("- {path}")), "{yanked}");
    }
    assert!(yanked.contains("## Comment on 3 locations"), "{yanked}");
}

/// `cc`, `cy`, and `cd` work while the unreviewed list or the search list is focused, acting on the item that the list
/// selects without leaving the list.
#[tokio::test(flavor = "multi_thread")]
async fn comment_chords_work_in_the_unreviewed_and_search_lists() {
    let repo = two_files();
    let mut app = TestApp::launch(repo.root()).await;

    // In the unreviewed list, write, yank, and delete a comment on the selected hunk.
    app.keys(["sr", "j", "cc", "From unreviewed.", "<enter>"]).await;
    assert_eq!(app.selection().focused, Focused::Pane(Pane::List));
    assert_eq!(app.list().kind, ListKind::Unreviewed);
    assert_eq!(
        app.comments().map(|model| model.comment.body.as_ref()).collect_vec(),
        ["From unreviewed."]
    );

    app.keys(["cy"]).await;
    assert!(
        app.yanked()
            .last()
            .is_some_and(|yanked| yanked.contains("From unreviewed.")),
        "{:?}",
        app.yanked()
    );
    app.keys(["cd"]).await;
    assert_eq!(app.comments().count(), 0);
    assert_eq!(app.list().kind, ListKind::Unreviewed);

    // In the search list, write, yank, and delete a comment on the matched item.
    app.keys(["<esc>", "/", "a.rs", "<enter>", "cc", "From search.", "<enter>"])
        .await;
    assert_eq!(app.list().kind, ListKind::Search);
    assert_eq!(
        app.comments().map(|model| model.comment.body.as_ref()).collect_vec(),
        ["From search."]
    );
    app.keys(["cy", "cd"]).await;
    assert_eq!(app.comments().count(), 0);
}

/// `cc` always writes a new comment even when the selected item already has one, showing them one after another, and
/// `ce` opens one editor box per selected comment in sequence.
#[tokio::test(flavor = "multi_thread")]
async fn cc_adds_multiple_comments_per_item_and_ce_edits_them_one_by_one() {
    let repo = two_files();
    let mut app = TestApp::launch(repo.root()).await;

    // Write two comments on the same line of `a.rs`.
    app.keys(["ljll", "cc", "First note.", "<enter>", "cc", "Second note.", "<enter>"])
        .await;
    assert_eq!(
        app.comments().map(|model| model.comment.body.as_ref()).collect_vec(),
        ["First note.", "Second note."]
    );

    // Both comments appear one after the other under the line in the diff pane.
    let diff_comments = app
        .diff_pane()
        .visible()
        .filter_map(|(_, line)| match line.item {
            DiffItem::Comment { comment, .. } => Some(comment.comment.body.as_ref().to_owned()),
            _ => None,
        })
        .collect_vec();
    assert_eq!(diff_comments, ["First note.", "Second note."]);

    // `ce` edits them one at a time, advancing on `enter`.
    app.keys(["ce"]).await;
    let editor = app.comment_editor().expect("first comment editor is open");
    assert_eq!(editor.textarea.lines(), ["First note."]);
    assert_eq!(editor.batch_progress(), Some((1, 2)));
    app.keys([" (1)", "<enter>"]).await;

    let editor = app.comment_editor().expect("second comment editor is open");
    assert_eq!(editor.textarea.lines(), ["Second note."]);
    assert_eq!(editor.batch_progress(), Some((2, 2)));
    app.keys([" (2)", "<enter>"]).await;

    assert!(app.comment_editor().is_none());
    assert_eq!(
        app.comments().map(|model| model.comment.body.as_ref()).collect_vec(),
        ["First note. (1)", "Second note. (2)"]
    );

    // In the comments list, `%` + `ce` edits all selected comments one by one, and `esc` stops the batch early.
    app.keys(["sc%ce"]).await;
    assert_eq!(
        app.comment_editor().expect("first comment").textarea.lines(),
        ["First note. (1)"]
    );
    app.keys(["<esc>"]).await;
    assert!(app.comment_editor().is_none());

    // Saving 1/2 in a `ce` batch while extending ends extend mode even if 2/2 is cancelled with `esc`.
    app.keys(["<enter>vce", "!", "<enter><esc>"]).await;
    assert!(app.comment_editor().is_none());
    assert!(!app.selection().is_extending);

    // Submitting blank text on every comment in a `ce` batch saves nothing and keeps extend mode active.
    app.keys(["vce", "<c-a><c-k><enter>", "<c-a><c-k><enter>"]).await;
    assert!(app.comment_editor().is_none());
    assert!(app.selection().is_extending);
    app.keys(["<esc>"]).await;
}

/// `ce`, `cy`, and `cd` in a search over the comments list act on the matched comment(s) rather than falling back to
/// all comments on the underlying line.
#[tokio::test(flavor = "multi_thread")]
async fn comment_chords_in_search_of_comments_act_on_matched_comments() {
    let repo = two_files();
    let mut app = TestApp::launch(repo.root()).await;

    app.keys(["ljll", "cc", "First note.", "<enter>", "cc", "Second note.", "<enter>"])
        .await;

    // Search the comments list for the second comment alone.
    app.keys(["sc/Second<enter>"]).await;
    assert_eq!(app.list().len(), 1);

    // `ce` opens only the matched comment (not a 1/2 batch with "First note.").
    app.keys(["ce"]).await;
    let editor = app.comment_editor().expect("matched comment editor is open");
    assert_eq!(editor.textarea.lines(), ["Second note."]);
    assert_eq!(editor.batch_progress(), None);
    app.keys(["!", "<enter>"]).await;
    assert!(app.comment_editor().is_none());

    // `cy` yanks only the matched comment.
    app.keys(["cy"]).await;
    let yanked = app.yanked().last().expect("comment was yanked");
    assert!(yanked.contains("Second note.!"), "{yanked}");
    assert!(!yanked.contains("First note."), "{yanked}");

    // `cd` deletes only the matched comment, leaving "First note." intact.
    app.keys(["cd"]).await;
    assert_eq!(
        app.comments().map(|model| model.comment.body.as_ref()).collect_vec(),
        ["First note."]
    );
}

/// Across multiple commits, the comments list and yanked Markdown both follow review order, from the bottom of the
/// stack up, regardless of the order in which the comments were written.
#[tokio::test(flavor = "multi_thread")]
async fn comments_list_and_yanked_markdown_follow_review_order_from_bottom_to_top() {
    let repo = stack();
    let first = repo.find("first: add b").change_id();
    let second = repo.find("second: add c").change_id();
    let mut app = TestApp::launch(repo.root()).await;

    // Write on the newer commit first, then on the older commit.
    app.keys([
        "k",
        "cc",
        "On newer commit.",
        "<enter>",
        "j",
        "cc",
        "On older commit.",
        "<enter>",
    ])
    .await;

    assert_eq!(
        app.comments().map(|model| model.comment.body.as_ref()).collect_vec(),
        ["On older commit.", "On newer commit."]
    );

    app.keys(["sc%cy"]).await;

    let first: &str = first.as_ref();
    let second: &str = second.as_ref();
    assert_eq!(
        app.yanked(),
        [formatdoc! {r#"
            # Review of {}

            ## Commit

            On older commit.

            # Review of {}

            ## Commit

            On newer commit.
        "#, &first[..8], &second[..8]}]
    );
}
