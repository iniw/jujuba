use indoc::indoc;
use itertools::Itertools as _;
use jujuba_keymap::ListKind;
use jujuba_model::{LineNumber, RepoPath, Side};
use jujuba_repo_fixture::TestRepo;
use rstest::rstest;

use super::{TestApp, support::*};
use crate::{
    app::PathStep,
    view::panes::{DiffItem, DiffSide, PaneModel, RowSides, SideLine},
};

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

    app.keys([
        // Move from the commit into the hunk's context line `one`, then down to the added `alpha` line.
        "l", "j", "ll", "jjjj", // Search for "compute" by regex.
        "/", "compute", "<enter>",
    ])
    .await;
    let list = app.list();
    assert_eq!((list.kind, list.head, list.items.len()), (ListKind::Search, Some(3), 6));

    app.keys([
        // Leave the search list, move to the removed `gamma` line, extend to the added `beta` line, and open in editor.
        "<esc>", "k", "v", "jj", "o",
    ])
    .await;
    assert_eq!(app.opened(), [(repo.root().join("f"), 2)]);

    app.keys(["cc"]).await;
    let editor = app.comment_editor().expect("the comment editor is open");
    assert!(editor.place.starts_with("f:"), "{}", editor.place);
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
    let trunk = repo.commit(&[], "trunk", &[("f", Some(old))]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(&[&trunk], "rewrite", &[("f", Some(new))]);
    repo.edit(&commit);

    repo
}

/// Whether the diff pane renders the line containing `text` side by side (`Some(true)`), inline (`Some(false)`), or
/// not at all (`None`).
fn line_is_split(app: &TestApp, text: &str) -> Option<bool> {
    app.diff_pane().visible().find_map(|(_, line)| match line.item {
        DiffItem::Rows {
            sides: RowSides::Split { old, new },
            ..
        } => {
            let has = |side: &DiffSide<'_>| matches!(side.line, SideLine::Text(ref row) if row.text.contains(text));

            (has(&old) || has(&new)).then_some(true)
        }
        DiffItem::Rows {
            sides: RowSides::Inline(side),
            ..
        } => matches!(side.line, SideLine::Text(ref row) if row.text.contains(text)).then_some(false),
        _ => None,
    })
}

/// Side by side, a modified file shows its old and new lines next to each other, and an added file shows inline, as its
/// old side would stay empty.
#[tokio::test(flavor = "multi_thread")]
async fn auto_shows_an_added_file_inline_and_split_gives_it_two_columns() {
    let repo = TestRepo::build_once(|| {
        let mut repo = TestRepo::init();
        let trunk = repo.commit(&[], "trunk", &[("a.rs", Some("fn a() {}\n"))]);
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

    assert_eq!(line_is_split(&app, "fn a() -> u32 { 1 }"), Some(true));
    assert_eq!(line_is_split(&app, "fn b() {}"), Some(false));

    app.keys([
        // Enter the diff pane, cycle split mode twice (Auto -> Inline -> Split), and return to the stack pane.
        "ll", " v", " v", "hh",
    ])
    .await;
    app.resize(120, 40);
    assert_eq!(line_is_split(&app, "fn b() {}"), Some(true));
    assert!(!app.diff_pane().header().is_inline_for_width);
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
    app.keys(["l", "j", "l", " w"]).await;
    let before = app.screen().pane("Diff").rows;
    let selection = app.selection_state();

    app.keys(["z", "llll", "<esc>"]).await;
    let screen = app.screen();
    let rows = screen.pane("Diff").rows;
    assert!(rows.iter().any(|row| row.starts_with("1  ┊-abcdefghijkl")), "{screen}");
    assert!(
        rows.iter()
            .any(|row| row.starts_with("  1┊") && row.contains("+abcdefghijkl")),
        "{screen}"
    );
    assert_eq!(app.selection_state(), selection);

    app.keys(["z", "hhhh", "<esc>"]).await;
    assert_eq!(app.screen().pane("Diff").rows, before);

    app.keys(["z", "L", "<esc>"]).await;
    let screen = app.screen();
    assert!(screen.contains("+efghijkl"), "{screen}");
    assert_eq!(app.selection_state(), selection);

    app.keys(["z", "H", "<esc>"]).await;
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
    let mut app = TestApp::launch(repo.root()).await;

    // The diff pane of the harness's screen is too narrow for the hunks side by side, so they show inline, which the
    // pane's header says.
    app.keys(["l"]).await;
    assert!(app.diff_pane().header().is_inline_for_width);
    app.keys(["h"]).await;
    assert_eq!(line_is_split(&app, "fn a() -> u32 { 1 }"), Some(false));

    // A wider screen shows the removed line next to the added line that replaced it, the context on both sides, and the
    // inserted line on the right alone.
    app.resize(200, 30);
    assert!(app.diff_pane().visible().any(|(_, line)| matches!(
        line.item,
        DiffItem::Rows {
            sides: RowSides::Split { ref old, ref new },
            ..
        } if matches!(old.line, SideLine::Text(ref row) if row.text == "fn a() -> u32 { 1 }")
            && matches!(new.line, SideLine::Text(ref row) if row.text == "fn a() -> u32 { 2 }")
    )));
    assert!(app.diff_pane().visible().any(|(_, line)| matches!(
        line.item,
        DiffItem::Rows {
            sides: RowSides::Split { ref old, ref new },
            ..
        } if matches!(old.line, SideLine::Text(ref row) if row.text == "fn b() {}")
            && matches!(new.line, SideLine::Text(ref row) if row.text == "fn b() {}")
    )));
    assert!(app.diff_pane().visible().any(|(_, line)| matches!(
        line.item,
        DiffItem::Rows {
            sides: RowSides::Split { ref old, ref new },
            ..
        } if matches!(old.line, SideLine::Empty)
            && matches!(new.line, SideLine::Text(ref row) if row.text == "fn inserted() {}")
    )));

    // The selection goes through the lines: the removed line, then the added line on the same row, on its side.
    app.keys(["l", "j", "ll"]).await;
    assert_eq!(
        app.head_path().steps,
        [
            PathStep::File(RepoPath::new("src/lib.rs")),
            PathStep::Hunk { index: 0, count: 1 },
            PathStep::Line {
                side: Side::Old,
                number: LineNumber::new(1),
            },
        ]
    );
    app.keys(["j"]).await;
    assert_eq!(
        app.head_path().steps,
        [
            PathStep::File(RepoPath::new("src/lib.rs")),
            PathStep::Hunk { index: 0, count: 1 },
            PathStep::Line {
                side: Side::New,
                number: LineNumber::new(1),
            },
        ]
    );
    let screen = app.screen();
    let start = app.position_of("+fn a() -> u32 { 2 }").expect("the added line shows");
    let cells = &app.cells()[usize::from(start.y)];
    assert_eq!(
        cells[usize::from(start.x)].1.bg,
        Some(crate::view::SELECTION_BACKGROUND),
        "{screen}"
    );
    let removed = app.position_of("-fn a() -> u32 { 1 }").expect("the removed line shows");
    assert_ne!(
        cells[usize::from(removed.x)].1.bg,
        Some(crate::view::SELECTION_BACKGROUND),
        "{screen}"
    );

    // A comment on the added line shows under its row.
    app.keys(["cc", "Why 2?", "<enter>"]).await;
    let lines = app.diff_pane().visible().map(|(_, line)| line).collect_vec();
    let added_row = lines.iter().position(|line| {
        matches!(
            line.item,
            DiffItem::Rows {
                sides: RowSides::Split { ref new, .. },
                ..
            } if matches!(new.line, SideLine::Text(ref row) if row.text == "fn a() -> u32 { 2 }")
        )
    });
    assert!(
        added_row.is_some_and(|row| matches!(
            lines.get(row + 1).map(|line| &line.item),
            Some(DiffItem::Comment { comment, .. }) if comment.comment.body.as_ref() == "Why 2?"
        )),
        "{lines:?}"
    );

    // `space v` shows the hunks inline.
    app.keys([" v"]).await;
    assert_eq!(line_is_split(&app, "fn a() -> u32 { 1 }"), Some(false));
}

/// Side by side, a selected hunk highlights the whole gutter of its rows, including the space between the line numbers
/// and the gutter separator.
#[tokio::test(flavor = "multi_thread")]
async fn selecting_a_hunk_side_by_side_highlights_the_gutter_and_separator() {
    let repo = paired_lines();
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(200, 30);

    app.keys(["l", "j", "l"]).await;
    let screen = app.screen();
    let gutter = app.position_of("1 1┊ one").expect("the context row shows");
    let cells = &app.cells()[usize::from(gutter.y)];

    for offset in 0..4 {
        assert_eq!(
            cells[usize::from(gutter.x) + offset].1.bg,
            Some(crate::view::SELECTION_BACKGROUND),
            "gutter cell {offset} is not highlighted:\n{screen}"
        );
    }
}

#[rstest]
#[case::inline(false)]
#[case::split(true)]
#[tokio::test(flavor = "multi_thread")]
async fn every_line_of_multiple_commits_shows_in_inline_and_split_layouts(#[case] split: bool) {
    let old = (1..=20).map(|line| format!("{line}\n")).collect::<String>();
    let new = old.replace("2\n", "two\n").replace("19\n", "nineteen\n");
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[("a", Some("a\n")), ("b", Some(&old))]);
    repo.set_trunk(&trunk);
    let first = repo.commit(&[&trunk], "first\nsecond\n", &[("a", Some("b\n"))]);
    let second = repo.commit(&[&first], "", &[("b", Some(&new))]);
    repo.edit(&second);

    let mut app = TestApp::launch(repo.root()).await;
    app.resize(200, 40);
    if !split {
        app.keys(["ll", " v", "hh"]).await;
    }

    // Launch starts on `first` (multi-line description + 1-hunk file); `k` moves up to `second` (empty description +
    // 2-hunk file).
    assert_eq!(line_is_split(&app, "b"), Some(split));
    assert!(
        app.diff_pane()
            .visible()
            .any(|(_, line)| matches!(line.item, DiffItem::DescriptionLine { text, .. } if text == "second"))
    );

    app.keys(["k"]).await;
    assert_eq!(line_is_split(&app, "two"), Some(split));
    assert!(
        app.diff_pane()
            .visible()
            .any(|(_, line)| matches!(line.item, DiffItem::DescriptionPlaceholder { .. }))
    );

    // Updating only the second commit's description updates its diff while keeping the first commit intact.
    repo.describe(&second, "a description now\n");
    app.wait_until_state(|app| {
        app.diff_pane()
            .visible()
            .any(|(_, line)| matches!(line.item, DiffItem::DescriptionLine { text, .. } if text == "a description now"))
    })
    .await;
    app.keys(["j"]).await;
    assert!(
        app.diff_pane()
            .visible()
            .any(|(_, line)| matches!(line.item, DiffItem::DescriptionLine { text, .. } if text == "first"))
    );
}
