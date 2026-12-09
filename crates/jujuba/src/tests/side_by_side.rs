use crossterm::event::KeyCode;
use indoc::indoc;
use repo_fixture::TestRepo;
use rstest::rstest;
use tempfile::TempDir;

use super::TestApp;

use super::support::*;

/// Side by side, an added line shows in the row of the removed line that it pairs with, so it comes before the removed
/// lines below that one, although the document has it after them. The search list and the ends of a selection follow
/// the document's order: a regex starts its list at the first match after the focus in that order, and when the
/// selection goes from a removed line to such an added line, `o` opens the first added line that the selection holds,
/// and `cc` writes a comment on the selected lines rather than on the whole file.
#[tokio::test(flavor = "multi_thread")]
async fn side_by_side_the_lines_of_a_hunk_are_in_document_order() {
    let repo = paired_lines();
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(200, 30);

    // From the context line `one` to the added `alpha` line, whose row is that of the removed one.
    app.keys(["ljll"]).await;
    app.keys(["jjjj"]).await;
    app.keys(["/"]).await;
    app.ctrl('r').await;
    app.type_text("compute").await;
    app.key(KeyCode::Enter).await;
    assert_eq!(search_place(&mut app), "4/6", "{}", app.screen());
    app.key(KeyCode::Esc).await;

    // From the removed `gamma` line, in extend mode, to the added `beta` line.
    app.keys(["kvjj"]).await;
    app.keys(["o"]).await;
    assert_eq!(app.opened(), [(repo.root().join("f"), 2)]);

    app.keys(["cc"]).await;
    let screen = app.screen();
    assert!(screen.contains("Comment · f:"), "{screen}");
}

/// A file whose three middle lines the working-copy commit rewrites, so that side by side each removed line shares its
/// row with the added line that replaces it.
fn paired_lines() -> TestRepo {
    let old = indoc! {"
        one
        let alpha = compute(a, b);
        let beta = compute(c, d);
        let gamma = compute(e, f);
        five
    "};
    let new = indoc! {"
        one
        let alpha = compute(a, x);
        let beta = compute(c, y);
        let gamma = compute(e, z);
        five
    "};
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("f", Some(old))]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(&[&trunk], "rewrite", &[("f", Some(new))]);
    repo.edit(&commit);

    repo
}

/// Side by side, a modified file shows its old and new lines next to each other, and an added file shows inline, as its
/// old side would stay empty.
#[tokio::test(flavor = "multi_thread")]
async fn auto_shows_an_added_file_inline_and_split_gives_it_two_columns() {
    let repo = TestRepo::build_once(|| {
        let mut repo = TestRepo::init();
        let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("a.rs", Some("fn a() {}\n"))]);
        repo.set_trunk(&trunk);
        let commit = repo.commit(
            &[&trunk],
            "change",
            &[("a.rs", Some("fn a() -> u32 { 1 }\n")), ("b.rs", Some("fn b() {}\n"))],
        );
        repo.edit(&commit);

        repo
    });
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(200, 40);

    let rows = app.screen().pane("Diff").rows;
    // Side by side, a separator goes between the halves of each row.
    let is_split = |text: &str| rows.iter().find(|row| row.contains(text)).map(|row| row.contains('│'));
    assert_eq!(is_split("+fn a() -> u32 { 1 }"), Some(true), "{}", app.screen());
    assert_eq!(is_split("+fn b() {}"), Some(false), "{}", app.screen());

    app.keys(["ll v vhh"]).await;
    app.resize(120, 40);
    let screen = app.screen();
    assert!(
        screen
            .pane("Diff")
            .rows
            .iter()
            .any(|row| row.contains("+fn b() {}") && row.contains('│')),
        "{screen}"
    );
    assert!(!screen.contains("inline: too narrow"), "{screen}");
}

#[rstest]
#[case::inline(120)]
#[case::split(200)]
#[tokio::test(flavor = "multi_thread")]
async fn view_mode_scrolls_diff_text_without_moving_the_selection_or_gutters(#[case] width: u16) {
    let rest = "abcdefghijklmnopqrstuvwxyz".repeat(4);
    let repo = rust_change(&format!("old_{rest}\n"), &format!("new_{rest}\n"));
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(width, 30);
    app.keys(["ljl"]).await;
    let before = app.screen().pane("Diff").rows;
    let path = focus_path(&mut app);

    press(&mut app, "zllll\x1b").await;
    let screen = app.screen();
    let rows = screen.pane("Diff").rows;
    assert!(rows.iter().any(|row| row.starts_with("1  ┊-abcdefghijkl")), "{screen}");
    assert!(
        rows.iter()
            .any(|row| row.starts_with("  1┊") && row.contains("+abcdefghijkl")),
        "{screen}"
    );
    assert_eq!(focus_path(&mut app), path);

    press(&mut app, "zhhhh\x1b").await;
    assert_eq!(app.screen().pane("Diff").rows, before);

    press(&mut app, "zL\x1b").await;
    let screen = app.screen();
    assert!(screen.contains("+efghijkl"), "{screen}");
    assert_eq!(focus_path(&mut app), path);

    press(&mut app, "zH\x1b").await;
    assert_eq!(app.screen().pane("Diff").rows, before);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_hunks_show_side_by_side_where_the_pane_is_wide_enough_until_space_v() {
    let repo = rust_change(
        indoc! {"
            fn a() -> u32 { 1 }
            fn b() {}
            fn c() {}
        "},
        indoc! {"
            fn a() -> u32 { 2 }
            fn b() {}
            fn inserted() {}
            fn c() {}
        "},
    );
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;

    // The diff pane of the harness's screen is too narrow for the hunks side by side, so they show inline, which the
    // pane's header says.
    app.keys(["l"]).await;
    assert!(app.screen().contains("inline: "), "{}", app.screen());
    app.keys(["h"]).await;
    assert!(
        app.screen()
            .line_with("-fn a()")
            .is_some_and(|line| !line.contains("+fn a()"))
    );

    // A wider screen shows the removed line next to the added line that replaced it, the context on both sides, and the
    // inserted line on the right alone.
    app.resize(200, 30);
    let screen = app.screen();
    assert!(
        screen
            .line_with("-fn a() -> u32 { 1 }")
            .is_some_and(|line| line.contains("+fn a() -> u32 { 2 }")),
        "{screen}"
    );
    assert_eq!(
        screen
            .line_with(" fn b() {}")
            .map(|line| line.matches("fn b() {}").count()),
        Some(2),
        "{screen}"
    );
    assert!(
        screen
            .pane("Diff")
            .rows
            .iter()
            .any(|row| row.starts_with("2 2┊") && row.contains("fn b() {}")),
        "{screen}"
    );
    assert!(
        screen
            .line_with("+fn inserted")
            .is_some_and(|line| !line.contains("-fn")),
        "{screen}"
    );

    // The selection goes through the lines: the removed line, then the added line on the same row, on its side.
    app.keys(["ljll"]).await;
    assert!(statusline(&mut app).contains("› -1"), "{}", app.screen());
    app.keys(["j"]).await;
    let screen = app.screen();
    assert!(statusline(&mut app).contains("› 1"), "{screen}");
    let start = app.position_of("+fn a() -> u32 { 2 }").expect("the added line shows");
    let cells = &app.cells()[usize::from(start.y)];
    assert_eq!(
        cells[usize::from(start.x)].1.bg,
        Some(crate::SELECTION_BACKGROUND),
        "{screen}"
    );
    let removed = app.position_of("-fn a() -> u32 { 1 }").expect("the removed line shows");
    assert_ne!(
        cells[usize::from(removed.x)].1.bg,
        Some(crate::SELECTION_BACKGROUND),
        "{screen}"
    );

    // A comment on the added line shows under its row.
    app.keys(["cc"]).await;
    app.type_text("Why 2?\n").await;
    let screen = app.screen();
    assert!(
        row_after(screen.to_string().lines(), "+fn a() -> u32 { 2 }").is_some_and(|row| row.contains("Why 2?")),
        "{screen}"
    );

    // `space v` shows the hunks inline, which survives a restart.
    app.keys([" v"]).await;
    let mut app = restart(app, repo.root(), state_dir.path()).await;
    app.resize(200, 30);
    let screen = app.screen();
    assert!(
        screen
            .line_with("-fn a() -> u32 { 1 }")
            .is_some_and(|line| !line.contains("+fn a() -> u32 { 2 }")),
        "{screen}"
    );
}

/// Side by side, a selected hunk highlights the whole gutter of its rows, including the space between the line numbers
/// and the gutter separator.
#[tokio::test(flavor = "multi_thread")]
async fn selecting_a_hunk_side_by_side_highlights_the_gutter_and_separator() {
    let repo = paired_lines();
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(200, 30);

    app.keys(["ljl"]).await;
    let screen = app.screen();
    let gutter = app.position_of("1 1┊ one").expect("the context row shows");
    let cells = &app.cells()[usize::from(gutter.y)];
    for offset in 0..4 {
        assert_eq!(
            cells[usize::from(gutter.x) + offset].1.bg,
            Some(crate::SELECTION_BACKGROUND),
            "gutter cell {offset} is not highlighted:\n{screen}"
        );
    }
}
