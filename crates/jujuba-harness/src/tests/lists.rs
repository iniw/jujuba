use crossterm::event::KeyCode;
use itertools::Itertools as _;
use ratatui::layout::Position;
use repo_fixture::TestRepo;
use rstest::rstest;

use crate::Harness;

use super::support::*;

#[tokio::test(flavor = "multi_thread")]
async fn the_unreviewed_list_shows_its_item_complete_in_every_pane_and_r_goes_through_it_in_review_order() {
    let repo = rust_stack();
    let mut app = Harness::launch(repo.root()).await;
    let mut regressions = Vec::new();

    // The first items are the description and the hunk of the oldest commit, far below the newest, which the tree
    // selects.
    for code in [KeyCode::Char('s'), KeyCode::Char('u')] {
        press_checking_frames(&mut app, code, &mut regressions).await;
    }
    let screen = app.screen();
    assert!(focus_path(&mut app).ends_with("› description › hunk 1/1"), "{screen}");
    assert!(screen.contains("Unreviewed ·  1/24"), "{screen}");
    press_checking_frames(&mut app, KeyCode::Char('r'), &mut regressions).await;
    let screen = app.screen();
    assert!(statusline(&mut app).contains("src/c00.rs › hunk 1/1"), "{screen}");
    assert!(
        shows_entry(&screen, "src/c00.rs") && screen.contains("+fn c00_0() {}"),
        "{screen}"
    );
    assert!(
        screen.selected_lines().any(|line| line.contains("commit 00")),
        "the stack pane highlights the item's commit:\n{screen}"
    );
    assert!(
        screen.selected_lines().any(|line| line.contains("+fn c00_0() {}")),
        "the diff pane highlights the item's hunk:\n{screen}"
    );

    // `r` marks the item and shows the next one in its place: the description and then the hunk of the next newer
    // commit. `j` and `k` move between the items.
    for (code, place) in [
        (KeyCode::Char('r'), "description"),
        (KeyCode::Char('r'), "src/c01.rs › hunk 1/1"),
        (KeyCode::Char('r'), "description"),
        (KeyCode::Char('r'), "src/c02.rs › hunk 1/1"),
        (KeyCode::Char('j'), "description"),
        (KeyCode::Char('k'), "src/c02.rs › hunk 1/1"),
    ] {
        press_checking_frames(&mut app, code, &mut regressions).await;
        let status = statusline(&mut app);
        assert!(status.contains(place), "after {code:?}:\n{}", app.screen());
    }

    // `enter` goes to the items: the tree selects the item, and the panes stay, so `j` goes on from there.
    let before = app.screen().to_string();
    press_checking_frames(&mut app, KeyCode::Enter, &mut regressions).await;
    let screen = app.screen();
    let diff_rows = |screen: &str| {
        screen
            .lines()
            .skip(1)
            .take(10)
            .map(|line| line.get(30..90).unwrap_or_default().to_owned())
            .collect_vec()
    };
    assert_eq!(diff_rows(&screen.to_string()), diff_rows(&before), "{screen}");
    assert!(
        statusline(&mut app).contains("src/c02.rs › hunk 1/1")
            && focused_title(&mut app).as_deref() != Some("Unreviewed"),
        "{screen}"
    );
    app.keys("hhj").await;
    assert!(focused_commit_row(&mut app).contains("commit 01"), "{}", app.screen());

    assert!(
        regressions.is_empty(),
        "{} frames less complete than the one before:\n{}",
        regressions.len(),
        regressions.join("\n")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_unreviewed_list_takes_new_hunks_in_review_order_and_keeps_its_item() {
    let repo = rust_stack();
    let mut app = Harness::launch(repo.root()).await;
    // The hunk of the second commit, after the description and the hunk of the first and its own description.
    app.keys("sujjj").await;
    assert!(statusline(&mut app).contains("src/c01.rs"), "{}", app.screen());

    // The agent adds a file to the working-copy commit, the newest, whose hunk comes last in review order.
    repo.write("src/new.rs", "fn new() {}\n");
    app.wait_until(|screen| screen.line_with("commit 11").is_some_and(|line| line.contains("0/3")))
        .await;
    app.settle().await;
    assert!(
        statusline(&mut app).contains("src/c01.rs"),
        "the item stays:\n{}",
        app.screen()
    );

    press(&mut app, "ze\x1b").await;
    assert!(statusline(&mut app).contains("src/new.rs"), "{}", app.screen());
    app.keys("k").await;
    assert!(statusline(&mut app).contains("src/c11.rs"), "{}", app.screen());
}

/// A list without items opens as any list does: it takes the keys, and the list panel shows it. So `s/` before any
/// search opens the search list rather than the search prompt.
#[rstest]
#[case::comments("sc", "Comments")]
#[case::search_before_any_search("s/", "Search")]
#[tokio::test(flavor = "multi_thread")]
async fn a_list_without_items_opens(#[case] keys: &str, #[case] name: &str) {
    let repo = stack();
    let mut app = Harness::launch(repo.root()).await;

    app.keys(keys).await;

    let screen = app.screen();
    assert_eq!(screen.pane(name).header, format!("{name} · 0/0"), "{screen}");
    assert_eq!(focused_title(&mut app).as_deref(), Some(name), "{screen}");
}

/// The panes show the item at the head of a list's cursor alone, and `r` marks every selected item, as `y` and `d`
/// act on every selected comment, and goes on to the item after them.
#[tokio::test(flavor = "multi_thread")]
async fn r_marks_the_selected_items_of_a_list_while_the_panes_show_its_head() {
    let repo = three_files();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 30);

    // The hunks of `a.rs` and `b.rs`, after the commit's description.
    app.keys("sujvj").await;
    let screen = app.screen();
    assert!(focus_path(&mut app).ends_with("› b.rs › hunk 1/1"), "{screen}");
    assert!(
        !is_selected_entry(&mut app, "a.rs") && is_selected_entry(&mut app, "b.rs"),
        "{screen}"
    );
    assert!(
        !shows_entry(&screen, "a.rs") && shows_entry(&screen, "b.rs"),
        "{screen}"
    );

    app.keys("r").await;

    assert_eq!(
        app.screen().pane("Unreviewed").header,
        "Unreviewed · 2/2",
        "{}",
        app.screen()
    );
    assert!(focus_path(&mut app).ends_with("› c.rs › hunk 1/1"), "{}", app.screen());
}

/// Whether the files pane shows `path`, a top-level file, as selected, which includes a file that holds the position.
fn is_selected_entry(app: &mut Harness, path: &str) -> bool {
    let rows = app.screen().pane("Files").rows;
    let Some(position) = rows
        .iter()
        .find(|row| row.split_whitespace().last() == Some(path))
        .and_then(|row| app.position_of(&format!("│{row}")))
    else {
        return false;
    };
    let cells = app.cells();
    let background = cells[usize::from(position.y)][usize::from(position.x) + 1].1.bg;

    [jujuba::SELECTION_BACKGROUND, jujuba::POSITION_BACKGROUND]
        .map(Some)
        .contains(&background)
}

/// `k` in a list without items keeps its cursor where the list was left, for the items that may come back.
#[tokio::test(flavor = "multi_thread")]
async fn k_in_a_list_without_items_that_was_left_on_its_third_item_moves_nothing() {
    let repo = two_files();
    let mut app = Harness::launch(repo.root()).await;
    // The third item of the unreviewed list, where `enter` leaves the list.
    app.keys("sujj").await;
    app.key(KeyCode::Enter).await;
    // The whole commit is reviewed from the stack pane, so nothing is left.
    app.keys("Hr").await;

    app.keys("suk").await;

    assert_eq!(
        app.screen().pane("Unreviewed").header,
        "Unreviewed · 0/0",
        "{}",
        app.screen()
    );
}

/// A list under another list reads the items as they are when `esc` goes back to it, so `r` in the search list over the
/// unreviewed list takes the marked hunk out of the unreviewed list too, whose cursor goes on to the next item.
#[tokio::test(flavor = "multi_thread")]
async fn esc_returns_to_the_unreviewed_list_without_the_item_that_r_marked_in_the_list_over_it() {
    let repo = two_files();
    let mut app = Harness::launch(repo.root()).await;
    // The unreviewed list on the hunk of `a.rs`, and the search list of its row over it.
    app.keys("suj/").await;
    app.ctrl('r').await;
    app.type_text("a\\.rs\n").await;

    app.keys("r").await;
    app.key(KeyCode::Esc).await;

    assert_eq!(
        app.screen().pane("Unreviewed").header,
        "Unreviewed · 2/2",
        "{}",
        app.screen()
    );
    assert!(
        app.screen().pane("Unreviewed").rows[1].contains("b.rs"),
        "{}",
        app.screen()
    );
}

/// The comments list under another list keeps its cursor on its comments when they change, so `d` after `esc` deletes
/// the comment that the list shows at its cursor.
#[tokio::test(flavor = "multi_thread")]
async fn d_after_esc_deletes_the_comment_at_the_cursor_of_a_comments_list_whose_comments_changed() {
    let mut repo = stack();
    let second = repo.working_copy();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 30);
    app.keys("ljl").await;
    write_comment(&mut app, "On c.").await;
    app.keys("Hjljl").await;
    write_comment(&mut app, "On b.").await;
    // The list's cursor is on its second comment, and the agent abandons the commit of the first.
    app.keys("scjsu").await;
    repo.abandon(&second);
    app.wait_until(|screen| !screen.contains("second: add c")).await;
    app.key(KeyCode::Esc).await;
    assert_eq!(
        app.screen().pane("Comments").header,
        "Comments · 1/1",
        "{}",
        app.screen()
    );

    app.keys("d").await;

    assert_eq!(
        app.screen().pane("Comments").header,
        "Comments · 0/0",
        "{}",
        app.screen()
    );
}

/// The comments list counts the comments in view, which leave out a comment on a commit that left the stack, and `d`
/// deletes each of them.
#[tokio::test(flavor = "multi_thread")]
async fn the_comments_list_counts_and_deletes_the_comments_in_view() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    repo.set_trunk(&trunk);
    let first = repo.commit(&[&trunk], "first", &[("a.rs", Some("fn a() {}\n"))]);
    let second = repo.commit(&[&first], "second", &[("b.rs", Some("fn b() {}\n"))]);
    repo.edit(&second);
    let mut app = Harness::launch(repo.root()).await;
    // A comment on the hunk of each commit, and one on the second commit.
    app.keys("ljl").await;
    write_comment(&mut app, "On b.").await;
    app.keys("H").await;
    write_comment(&mut app, "On the second.").await;
    app.keys("jljl").await;
    write_comment(&mut app, "On a.").await;
    app.keys("H").await;
    repo.abandon(&first);
    app.wait_until(|screen| !screen.contains("first")).await;
    app.keys("sc").await;

    for count in [2, 1] {
        let header = app.screen().pane("Comments").header;
        assert!(
            header.ends_with(&format!("/{count}")) && app.screen().pane("Comments").rows.len() == count,
            "{}",
            app.screen()
        );
        app.keys("d").await;
    }

    assert_eq!(
        app.screen().pane("Comments").header,
        "Comments · 0/0",
        "{}",
        app.screen()
    );
}

/// `u` in a list that opened over another list opens the list of the undone action alone, whose cursor then takes the
/// keys.
#[tokio::test(flavor = "multi_thread")]
async fn u_in_a_list_over_another_list_leaves_the_keys_to_the_list_of_the_undone_action() {
    let repo = two_files();
    let mut app = Harness::launch(repo.root()).await;
    app.keys("ljll").await;
    write_comment(&mut app, "Keep me.").await;
    app.keys("susc").await;
    app.keys("d").await;

    app.keys("u").await;
    app.keys("j").await;

    assert_eq!(focused_title(&mut app).as_deref(), Some("Comments"), "{}", app.screen());
    assert!(
        statusline(&mut app).contains("Wrapped around the list"),
        "{}",
        app.screen()
    );
}

/// `u` after `r` on several items of a list selects them all again, so that `r` marks them all again.
#[tokio::test(flavor = "multi_thread")]
async fn u_after_r_on_several_items_of_a_list_selects_them_again() {
    let repo = two_files();
    let mut app = Harness::launch(repo.root()).await;
    // The commit's description and the hunk of `a.rs`.
    app.keys("suvj").await;
    app.keys("r").await;

    app.keys("u").await;
    app.keys("r").await;

    assert_eq!(
        app.screen().pane("Unreviewed").header,
        "Unreviewed · 1/1",
        "{}",
        app.screen()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn su_lists_each_commit_s_description_before_its_hunks_and_r_and_cc_act_on_it() {
    let repo = stack();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(200, 40);

    // Review order: the oldest commit's description and hunk, then the newer commit's.
    app.keys("su").await;
    let rows = app.screen().pane("Unreviewed").rows;
    let places = rows
        .iter()
        .map(|row| ["description", "lib.rs", "c.rs"].map(|place| row.contains(place)))
        .collect_vec();
    assert_eq!(
        places,
        [
            [true, false, false],
            [false, true, false],
            [true, false, false],
            [false, false, true],
        ],
        "{}",
        app.screen()
    );
    assert!(
        rows.iter()
            .all(|row| !row.contains("first: add b") && !row.contains("@@") && !row.contains('+')),
        "unreviewed rows stop at the path:\n{}",
        app.screen()
    );
    assert!(
        focus_path(&mut app).ends_with("› description › hunk 1/1"),
        "{}",
        app.screen()
    );

    // `cc` comments on the description, which the list selected, once the list is left.
    app.key(KeyCode::Enter).await;
    write_comment(&mut app, "Say why.").await;
    app.keys("sc").await;
    assert!(
        app.screen()
            .pane("Comments")
            .rows
            .iter()
            .any(|row| row.contains("description") && row.contains("Say why.")),
        "{}",
        app.screen()
    );
    app.key(KeyCode::Enter).await;

    // `r` marks the description, and the list goes on to the hunk after it.
    app.keys("sur").await;
    let screen = app.screen();
    // The stack pane counts the description of the oldest commit as reviewed.
    assert!(
        screen
            .to_string()
            .lines()
            .any(|line| line.contains("lwrp first: add b") && line.contains("1/2")),
        "{screen}"
    );
    assert!(
        focus_path(&mut app).contains("› src/lib.rs › hunk 1/1"),
        "{}",
        app.screen()
    );
    assert_eq!(
        app.screen().pane("Unreviewed").header,
        "Unreviewed · 1/3",
        "{}",
        app.screen()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_description_that_the_agent_rewrote_comes_back_into_su() {
    let mut repo = two_files();
    let commit = repo.working_copy();
    let mut app = Harness::launch(repo.root()).await;
    // Wide enough for the statusline to show the whole path beside the notice.
    app.resize(140, 30);
    app.keys("su").await;
    app.keys("rrr").await;
    let progress = |app: &mut Harness| app.screen().line_with("lwrp two").unwrap_or_default().to_owned();
    assert!(progress(&mut app).contains("3/3"), "{}", app.screen());

    let described = repo.describe(&commit, "two files, described");
    repo.edit(&described);
    app.wait_for("1 description changed since your review").await;
    app.settle().await;

    app.keys("su").await;
    assert!(
        focus_path(&mut app).ends_with("› description › hunk 1/1"),
        "{}",
        app.screen()
    );
    assert!(progress(&mut app).contains("2/3"), "{}", app.screen());
    assert_eq!(
        app.screen().pane("Unreviewed").header,
        "Unreviewed · 1/1",
        "{}",
        app.screen()
    );
}

/// The wheel does what `j` and `k` do, so with a list open it moves the list's cursor.
#[tokio::test(flavor = "multi_thread")]
async fn the_wheel_moves_a_list_s_cursor() {
    let repo = stack();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 30);
    app.keys("su").await;
    let first = app.screen().pane("Unreviewed").header;
    let pane = app.position_of("Diff").expect("the screen shows the diff pane");
    let pane = Position::new(pane.x, pane.y + 3);

    app.wheel(pane, true).await;
    let second = app.screen().pane("Unreviewed").header;
    app.wheel(pane, false).await;

    assert!(first.contains(" 1/"), "{first}");
    assert!(second.contains(" 2/"), "{second}\n{}", app.screen());
    assert_eq!(app.screen().pane("Unreviewed").header, first, "{}", app.screen());
}

/// `r` on items of a list in several commits marks each of them in its own commit, and nothing between them.
#[tokio::test(flavor = "multi_thread")]
async fn r_on_items_in_several_commits_marks_each_of_them() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(
        &[&repo.root_commit()],
        "trunk",
        &[("f", Some(&numbered_lines(1..=40, &[])))],
    );
    repo.set_trunk(&trunk);
    // Each commit changes two lines of `f`, far enough apart that each change is a hunk of its own.
    let first = repo.commit(&[&trunk], "first", &[("f", Some(&numbered_lines(1..=40, &[2, 22])))]);
    let second = repo.commit(
        &[&first],
        "second",
        &[("f", Some(&numbered_lines(1..=40, &[2, 12, 22, 32])))],
    );
    repo.edit(&second);
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 40);

    // In review order, the items are the description of the first commit, its hunks of `line 2` and `line 22`, and
    // then the description of the second commit and its hunks of `line 12` and `line 32`. These are the hunk of
    // `line 22`, the second description and the hunk of `line 12`.
    press(&mut app, "suzg\x1bjjvjj").await;
    app.keys("r").await;

    let rows = app.screen().pane("Stack").rows;
    assert!(
        rows.iter().any(|row| row.contains("first") && row.contains("1/3"))
            && rows.iter().any(|row| row.contains("second") && row.contains("2/3")),
        "{}",
        app.screen()
    );
}

/// Pressing `esc` in a list opened from the tree returns the selection to where it was, while keeping the list shown in
/// the list panel.
#[tokio::test(flavor = "multi_thread")]
async fn esc_in_a_list_keeps_that_list_shown_in_the_list_panel() {
    let repo = stack();
    let mut app = Harness::launch(repo.root()).await;
    let before = focus_path(&mut app);

    app.keys("su").await;
    assert_ne!(focus_path(&mut app), before, "{}", app.screen());
    app.key(KeyCode::Esc).await;

    let screen = app.screen();
    assert_eq!(focus_path(&mut app), before, "{screen}");
    assert!(screen.contains("┌ Unreviewed ·"), "{screen}");
}
