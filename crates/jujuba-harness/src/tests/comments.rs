use crossterm::event::KeyCode;
use indoc::formatdoc;
use itertools::Itertools as _;
use jujuba::YankError;
use repo_fixture::TestRepo;
use rstest::rstest;
use tempfile::TempDir;

use crate::Harness;

use super::support::*;

#[tokio::test(flavor = "multi_thread")]
async fn s_c_percent_y_d_yanks_the_comments_as_markdown_and_clears_them() {
    let repo = two_files();
    let change = repo.working_copy().change_id();
    let mut app = Harness::launch(repo.root()).await;

    app.keys("ljll").await;
    write_comment(&mut app, "Why not a macro?").await;
    app.keys("sc%yd").await;
    let screen = app.screen();

    let id: &str = change.as_ref();
    assert_eq!(
        app.yanked(),
        [formatdoc! {r#"
            # Review of {} "two files"

            ## a.rs:1

            ```rust
            fn a() {{}}
            ```

            Why not a macro?
        "#, &id[..8]}]
    );
    assert!(!screen.contains("Why not a macro?"), "{screen}");
    assert!(screen.contains("Comments ·  0/0"), "{screen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn cc_on_the_node_of_a_comment_edits_it_and_the_comments_list_yanks_and_deletes() {
    let repo = two_files();
    let mut app = Harness::launch(repo.root()).await;
    for (keys, body) in [("ljll", "first"), ("hhjll", "second")] {
        app.keys(keys).await;
        write_comment(&mut app, body).await;
    }

    // In the tree, `y` and `d` don't apply.
    app.keys("yd").await;
    assert!(app.yanked().is_empty(), "{}", app.screen());
    assert!(
        statusline(&mut app).contains("`d` works only in the Comments list"),
        "{}",
        app.screen()
    );

    // `sc` opens the list on the first comment, `j` selects the second one, and `enter` goes to its line. `cc` there
    // edits the comment rather than adding a second one.
    app.keys("scj").await;
    app.key(KeyCode::Enter).await;
    app.keys("cc").await;
    app.type_text(" and more").await;
    app.key(KeyCode::Enter).await;
    assert!(app.screen().contains("┃ second and more"), "{}", app.screen());
    assert_eq!(
        app.screen().to_string().matches("┃ second").count(),
        1,
        "{}",
        app.screen()
    );

    // Saving a blank comment cancels the edit, as `esc` does, rather than deleting the comment.
    app.keys("sck").await;
    app.key(KeyCode::Enter).await;
    app.keys("cc").await;
    for _ in "first".chars() {
        app.key(KeyCode::Backspace).await;
    }
    app.key(KeyCode::Enter).await;
    assert!(app.screen().contains("┃ first"), "{}", app.screen());
    app.keys("scj").await;

    // `y` yanks the selected comment, and `d` deletes it.
    app.keys("y").await;
    assert!(
        app.yanked()
            .iter()
            .exactly_one()
            .is_ok_and(|yanked| yanked.contains("second and more") && !yanked.contains("first")),
        "{:?}",
        app.yanked()
    );
    app.keys("d").await;
    let screen = app.screen();
    assert!(screen.contains("┃ first") && !screen.contains("┃ second"), "{screen}");
    assert_eq!(
        focused_title(&mut app).as_deref(),
        Some("Comments"),
        "the list stays open:\n{screen}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_comment_on_a_token_shows_under_its_line_and_marks_the_token() {
    let repo = two_files();
    let mut app = Harness::launch(repo.root()).await;

    // From the commit to the line of `a.rs`, and its third token, the name `a`.
    app.keys("ljllljj").await;
    write_comment(&mut app, "Name it after what it does.").await;
    let screen = app.screen();

    assert!(
        row_after(screen.to_string().lines(), "+fn a() {}")
            .is_some_and(|row| row.contains("┃ Name it after what it does.")),
        "{screen}"
    );
    assert!(is_commented(&mut app, "+fn a() {}", "a()"), "{screen}");
    assert!(!is_commented(&mut app, "+fn a() {}", "fn a"), "{screen}");
    assert!(!is_commented(&mut app, "+fn a() {}", "() {}"), "{screen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_comment_on_tokens_of_two_lines_shows_under_the_second_and_marks_the_text_between() {
    let repo = one_file("r.rs", "let x = 1;\nlet y = 2;\n");
    let mut app = Harness::launch(repo.root()).await;

    // From the commit to the first line of `r.rs` and its token `x`, and in extend mode to the next line and its token
    // `y`.
    app.keys("ljllljj").await;
    app.keys("vhjljj").await;
    write_comment(&mut app, "Swap these.").await;
    let screen = app.screen();

    assert!(
        row_after(screen.to_string().lines(), "+let y = 2;").is_some_and(|row| row.contains("┃ Swap these.")),
        "{screen}"
    );
    assert!(is_commented(&mut app, "+let x = 1;", "x = 1;"), "{screen}");
    assert!(is_commented(&mut app, "+let y = 2;", "let y"), "{screen}");
    assert!(!is_commented(&mut app, "+let x = 1;", "let x"), "{screen}");
    assert!(!is_commented(&mut app, "+let y = 2;", " = 2;"), "{screen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_markdown_of_a_comment_on_a_token_names_its_line_and_column_and_quotes_it() {
    let repo = two_files();
    let change = repo.working_copy().change_id();
    let mut app = Harness::launch(repo.root()).await;
    app.keys("ljllljj").await;
    write_comment(&mut app, "Name it after what it does.").await;

    app.keys("sc%y").await;

    let id: &str = change.as_ref();
    assert_eq!(
        app.yanked(),
        [formatdoc! {r#"
            # Review of {} "two files"

            ## a.rs:1:4

            ```rust
            a
            ```

            Name it after what it does.
        "#, &id[..8]}]
    );
}

/// A click on the head of a selection of several files selects that file alone, without moving the position, and the
/// comment editor then opens right under the file's row rather than under the last file of the earlier selection.
#[tokio::test(flavor = "multi_thread")]
async fn the_comment_editor_opens_under_the_one_file_that_a_click_selects_from_several() {
    let repo = three_files();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 26);
    // The files from `a.rs` to `c.rs`, with the position on `a.rs`.
    press(&mut app, "ljjjvkk\x1b").await;
    app.click_on("a.rs             0/1").await;
    app.keys("cc").await;

    let screen = app.screen().to_string();
    let rows = screen.lines().collect_vec();
    let editor = rows.iter().position(|row| row.contains("┌ Comment"));
    let file = rows.iter().position(|row| row.contains("a.rs             0/1"));
    let (Some(editor), Some(file)) = (editor, file) else {
        panic!("the editor and the file both show:\n{screen}");
    };
    assert_eq!(file + 1, editor, "{screen}");
}

/// `cc` edits only a comment that holds all of the selection, so on lines 4 to 6, it writes a comment on them rather
/// than editing a comment on lines 3 to 5.
#[tokio::test(flavor = "multi_thread")]
async fn cc_on_lines_that_a_comment_holds_in_part_writes_a_comment_on_them() {
    let repo = one_file("f", &ten_lines("f"));
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 40);
    app.keys("ljlljjvjj").await;
    write_comment(&mut app, "On lines 3 to 5.").await;
    app.key(KeyCode::Esc).await;
    app.keys("kvjj").await;

    app.keys("cc").await;

    let screen = app.screen();
    let editor = screen.pane("Comment");
    assert!(
        editor.header.contains("f:4-6") && editor.rows.iter().all(|row| row.trim().is_empty()),
        "{screen}"
    );
}

/// A comment on a range holds each line or commit of the range, so on the middle one of a comment on three lines or
/// on three commits, `cc` edits it and `cd` deletes it. `keys` go to the first of the three.
#[rstest]
#[case::on_lines(one_file("f", &ten_lines("f")), "ljlljj")]
#[case::on_commits(three_commits().0, "")]
#[tokio::test(flavor = "multi_thread")]
async fn cc_and_cd_inside_a_range_act_on_the_comment_on_the_range(#[case] repo: TestRepo, #[case] keys: &str) {
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 40);
    app.keys(keys).await;
    app.keys("vjj").await;
    write_comment(&mut app, "On the three.").await;
    // Out of extend mode, `k` moves from the head, the third line or commit, to the second one.
    app.keys("vk").await;

    app.keys("cc").await;
    let screen = app.screen();
    assert_eq!(screen.pane("Comment").rows[0].trim(), "On the three.", "{screen}");
    app.key(KeyCode::Esc).await;

    app.keys("cd").await;
    assert!(statusline(&mut app).contains("Deleted 1 comment"), "{}", app.screen());
    assert!(!app.screen().contains("On the three."), "{}", app.screen());
}

/// `cy` yanks the comments that repeated presses of `cd` delete, and marks them sent. On a line, they are the comments
/// on the line, on its token and on its hunk, but not the one on another line, nor the one on the file, which is at a
/// level that the diff pane doesn't show. In the files pane, which shows one level, it is only the comment on the file.
#[rstest]
#[case::on_a_line("k", &["On line 3.", "On a token.", "On the hunk."])]
#[case::on_a_file("hh", &["On the file."])]
#[tokio::test(flavor = "multi_thread")]
async fn cy_yanks_the_comments_that_cd_deletes_one_per_press(#[case] keys: &str, #[case] reached: &[&str]) {
    let repo = one_file("f", &ten_lines("f"));
    let mut app = Harness::launch(repo.root()).await;
    // The list panel is wide enough for the comments' first lines.
    app.resize(200, 40);
    app.keys("lj").await;
    write_comment(&mut app, "On the file.").await;
    app.keys("l").await;
    write_comment(&mut app, "On the hunk.").await;
    // The line 3, and its first token.
    app.keys("ljj").await;
    write_comment(&mut app, "On line 3.").await;
    app.keys("l").await;
    write_comment(&mut app, "On a token.").await;
    // The line 4.
    app.keys("hj").await;
    write_comment(&mut app, "On line 4.").await;
    let all = [
        "On the file.",
        "On the hunk.",
        "On line 3.",
        "On a token.",
        "On line 4.",
    ];

    app.keys(keys).await;
    app.keys("cy").await;

    assert!(
        app.yanked()
            .iter()
            .exactly_one()
            .is_ok_and(|yanked| { all.iter().all(|body| yanked.contains(body) == reached.contains(body)) }),
        "{:?}",
        app.yanked()
    );
    // The files pane is too narrow for the bodies, so the comments list shows which comments are sent.
    app.keys("sc").await;
    let screen = app.screen();
    let rows = screen.pane("Comments").rows;
    assert!(
        all.iter().all(|body| {
            rows.iter()
                .any(|row| row.contains(body) && row.contains(" sent ") == reached.contains(body))
        }),
        "{screen}"
    );
    app.key(KeyCode::Esc).await;

    for _ in reached {
        app.keys("cd").await;
        assert!(statusline(&mut app).contains("Deleted 1 comment"), "{}", app.screen());
    }
    app.keys("cd").await;
    assert!(
        statusline(&mut app).contains("The selection has no comments"),
        "{}",
        app.screen()
    );
    let screen = app.screen();
    assert!(
        all.iter().all(|body| screen.contains(body) != reached.contains(body)),
        "{screen}"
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
    let mut app = Harness::launch(repo.root()).await;
    app.keys("ljll").await;
    write_comment(&mut app, "Send me later.").await;
    app.set_clipboard(move |_| {
        let system = arboard::Error::ClipboardNotSupported;
        Err(if terminal_fails {
            YankError::Failed {
                terminal: std::io::Error::other("the terminal is gone"),
                system,
            }
        } else {
            YankError::TerminalOnly(system)
        })
    });

    app.keys("scy").await;

    let screen = app.screen();
    assert_eq!(screen.contains("Sent · Send me later."), !terminal_fails, "{screen}");
    let notice = if terminal_fails {
        "Failed to put the text on a clipboard"
    } else {
        "only the terminal's has the text"
    };
    assert!(statusline(&mut app).contains(notice), "{screen}");
}

/// A `y` on comments that an earlier `y` sent yanks them again and changes nothing else: the comments stay sent in the
/// list and under their lines, the list stays on them, and one `u` still reopens them.
#[tokio::test(flavor = "multi_thread")]
async fn repeated_y_changes_nothing_after_the_first() {
    let repo = two_files();
    let mut app = Harness::launch(repo.root()).await;
    // The list panel is wide enough for the comments' first lines.
    app.resize(200, 40);
    app.keys("lj").await;
    write_comment(&mut app, "On the file.").await;
    app.keys("ll").await;
    write_comment(&mut app, "On the line.").await;
    app.keys("scy").await;
    let first = app.screen();

    app.keys("yyy").await;
    let screen = app.screen();

    assert!(
        app.yanked().len() == 4
            && app
                .yanked()
                .iter()
                .all(|yanked| yanked.contains("On the file.") && !yanked.contains("On the line.")),
        "{:?}",
        app.yanked()
    );
    assert_eq!(screen, first);
    assert!(screen.contains("┃ Sent · On the file."), "{screen}");
    let list = first.pane("Comments").rows;
    assert!(
        list.iter()
            .any(|row| row.contains(" sent ") && row.contains("On the file.")),
        "{first}"
    );

    // The repeated yanks recorded nothing to undo, so the second `u` undoes writing the comment on the line.
    app.keys("u").await;
    let screen = app.screen();
    assert!(
        statusline(&mut app).contains("Undid marking 1 comment sent"),
        "{screen}"
    );
    assert!(screen.contains("┃ On the file."), "{screen}");
    app.keys("u").await;
    assert!(!app.screen().contains("On the line."), "{}", app.screen());
}

/// An entry without text to comment on only has comments on it as a whole: a commit without a description on the
/// commit, which shows under the commit's row in the stack pane, and an empty file on the file. So at any level inside
/// such an entry, `cc` opens the comment that it wrote there rather than adding a second one, `cy` yanks it and `cd`
/// deletes it.
#[rstest]
#[case::empty_description_in_the_files_pane("l")]
#[case::empty_description_in_the_diff_pane("ll")]
#[case::line_of_an_empty_description("lll")]
#[case::empty_file_in_the_files_pane("lj")]
#[case::empty_file_in_the_diff_pane("ljl")]
#[case::row_of_an_empty_file("ljll")]
#[tokio::test(flavor = "multi_thread")]
async fn cc_inside_an_entry_without_text_opens_the_comment_that_it_wrote_there(#[case] select: &str) {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(&[&trunk], "", &[("empty", Some(""))]);
    repo.edit(&commit);
    let mut app = Harness::launch(repo.root()).await;
    app.keys(select).await;
    write_comment(&mut app, "On it.").await;

    app.keys("cc").await;
    let screen = app.screen();
    assert_eq!(screen.pane("Comment").rows[0].trim(), "On it.", "{screen}");
    app.key(KeyCode::Esc).await;

    app.keys("cy").await;
    assert!(
        app.yanked().len() == 1 && app.yanked()[0].contains("On it."),
        "{:?}",
        app.yanked()
    );

    app.keys("cd").await;
    assert!(statusline(&mut app).contains("Deleted 1 comment"), "{}", app.screen());
    assert!(!app.screen().contains("On it."), "{}", app.screen());
}

/// A comment on a commit shows in the stack pane, under the commit's row, and one on a file in the files pane, under
/// the file's row, not in the diff pane.
#[tokio::test(flavor = "multi_thread")]
async fn a_comment_on_a_commit_or_a_file_shows_under_its_row() {
    let repo = two_files();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 40);

    write_comment(&mut app, "Split this commit.").await;
    app.keys("lj").await;
    write_comment(&mut app, "Rename this file.").await;

    let screen = app.screen();
    let stack = screen.pane("Stack").rows;
    assert!(
        stack[1].contains("┃ Split this commit.") && stack[0].contains("two files"),
        "{screen}"
    );
    assert!(
        row_after(screen.pane("Files").rows, "a.rs").is_some_and(|row| row.contains("┃ Rename")),
        "{screen}"
    );
    assert!(
        !app.screen().pane("Diff").rows.iter().any(|line| line.contains('┃')),
        "{screen}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn cc_on_a_folder_writes_a_comment_on_it_that_survives_a_restart() {
    let repo = folders();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = Harness::launch_in(repo.root(), state_dir.path()).await;
    app.keys("ljjj").await;
    write_comment(&mut app, "Split this module.").await;
    let mut app = restart(app, repo.root(), state_dir.path()).await;
    app.resize(160, 40);

    // The comment shows under the folder's row, and the comments list selects the folder.
    let screen = app.screen();
    assert!(
        row_after(screen.pane("Files").rows, "▾ a/").is_some_and(|row| row.contains("┃ Split")),
        "{screen}"
    );
    app.keys("sc").await;
    assert!(focus_path(&mut app).ends_with("› src/a/"), "{}", app.screen());
    app.keys("y").await;
    assert!(
        app.yanked()
            .last()
            .is_some_and(|markdown| markdown.contains("## src/a/\n\nSplit this module.")),
        "{:?}",
        app.yanked()
    );

    // `cc` on the folder opens its comment rather than writing a second one. The editor is as wide as the files pane,
    // which on this wide screen is wide enough for the editor's header.
    app.key(KeyCode::Esc).await;
    app.resize(260, 40);
    app.keys("cc").await;
    let screen = app.screen();
    assert!(screen.contains(" Comment · sent · src/a/ "), "{screen}");
    assert_eq!(screen.pane("Comment").rows[0].trim(), "Split this module.", "{screen}");
}
