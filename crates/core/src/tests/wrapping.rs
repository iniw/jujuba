use std::assert_matches;

use indoc::indoc;
use jujuba_model::{LineNumber, Side};
use jujuba_repo_fixture::TestRepo;
use ratatui::style::Modifier;

use super::{PathStep, TestApp, support::*};
use crate::app::{DiffScroll, Notice, Warning, availability::Unavailability};

/// Split view wraps each side independently within its half, placing `↪` in each side's slot of the shared left gutter
/// only while that side continues. `<space>w` toggles wrapping off/on, updating the Settings menu and gating diff-pane
/// horizontal scrolling.
#[tokio::test(flavor = "multi_thread")]
async fn split_view_wraps_asymmetric_sides_and_toggles_with_space_w() {
    let old = indoc! {r#"
        fn before() {}
        let old_value = compute(alpha_one, beta_two, gamma_three, delta_four);
        fn after() {}
    "#};
    let new = indoc! {r#"
        fn before() {}
        let new_value = compute(alpha_one, beta_two, gamma_three, delta_four, epsilon_five, zeta_six, eta_seven, theta_eight, iota_nine, kappa_ten);
        fn after() {}
    "#};
    let repo = rust_change(old, new);
    let mut app = TestApp::launch(repo.root()).await;
    // Diff pane width ~116 cols => left text ~51 cols, right text ~57 cols.
    app.resize(190, 25);
    app.keys(["l", "j", "l"]).await;

    let screen = app.screen();
    let diff = screen.pane("Diff");

    // Row 2 has line numbers on both sides; continuation 1 has `↪ ↪`, continuation 2 has `  ↪` (only new continues).
    assert!(
        diff.rows.iter().any(|row| row.starts_with("2 2┊-let old_value")),
        "expected first row of paired change:\n{screen}"
    );
    assert!(
        diff.rows
            .iter()
            .any(|row| row.starts_with("↪ ↪┊ ") && row.contains("delta_four")),
        "expected both-side continuation indicator:\n{screen}"
    );
    assert!(
        diff.rows
            .iter()
            .any(|row| row.starts_with("  ↪┊ ") && row.contains("kappa_ten")),
        "expected right-only continuation indicator:\n{screen}"
    );
    assert!(
        diff.rows.iter().any(|row| row.contains("after()")),
        "line after wrapped pair remains visible:\n{screen}"
    );

    // Settings menu shows `Wrap · on`, and horizontal scroll in the diff pane is unavailable while wrap is on.
    app.keys([" "]).await;
    assert!(app.screen().contains("Wrap · on"), "{}", app.screen());
    app.keys(["<esc>", "zl"]).await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unavailable(Unavailability::WrapEnabled)))
    );
    app.keys(["<esc>"]).await;

    // Toggle wrap off with `<space>w`: lines collapse to single rows with `…` truncation and `z l` pans horizontally.
    app.keys([" w"]).await;
    let screen = app.screen();
    let diff = screen.pane("Diff");
    assert!(!diff.rows.iter().any(|row| row.contains('↪')), "{screen}");
    assert!(diff.rows.iter().any(|row| row.contains('…')), "{screen}");

    app.keys([" "]).await;
    assert!(app.screen().contains("Wrap · off"), "{}", app.screen());
    app.keys(["<esc>", "zL<esc>"]).await;
    let panned = app.screen();
    assert!(
        !panned
            .pane("Diff")
            .rows
            .iter()
            .any(|row| row.starts_with("2 2┊-let old")),
        "{panned}"
    );

    // Turning wrap back on resets diff horizontal scroll and restores wrapped rendering from column 0.
    app.keys([" w"]).await;
    let restored = app.screen();
    assert!(
        restored
            .pane("Diff")
            .rows
            .iter()
            .any(|row| row.starts_with("2 2┊-let old_value")),
        "{restored}"
    );
}

/// Commit descriptions, inline diff lines (with ending notes), and open inline comments in split halves all wrap,
/// while yanked comments stay folded to one line.
#[tokio::test(flavor = "multi_thread")]
async fn description_inline_diff_and_open_comments_wrap_while_yanked_comments_fold() {
    let description =
        "Summary line that is intentionally long enough to wrap across multiple rows in the narrow diff pane cleanly";
    let old = "let a = 1;\n";
    let new =
        "let very_long_inline_expression = combine(first_argument, second_argument, third_argument, fourth_argument);";
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[("f.rs", Some(old))]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(&[&trunk], description, &[("f.rs", Some(new))]);
    repo.edit(&commit);

    let mut app = TestApp::launch(repo.root()).await;
    // Inline diff width (~60 cols) so both description and diff line wrap.
    app.resize(110, 30);

    let screen = app.screen();
    let diff = screen.pane("Diff");
    assert!(diff.rows.iter().any(|row| row.starts_with("1┊Summary")), "{screen}");
    assert!(diff.rows.iter().any(|row| row.starts_with("↪┊")), "{screen}");
    assert!(diff.rows.iter().any(|row| row.starts_with("  ↪┊ ")), "{screen}");
    assert!(
        diff.rows.iter().any(|row| row.contains("no newline at end")),
        "ending note renders on the last wrapped row:\n{screen}"
    );

    // Switch to wide split view and add a long inline comment on the added line: it wraps inside its split half.
    app.resize(180, 30);
    app.keys([
        "l",
        "j",
        "ll",
        "j",
        "cc",
        "This review comment is long enough to wrap across multiple rows inside the right half of split view",
        "<enter>",
    ])
    .await;

    let screen = app.screen();
    let comment_rows = screen.pane("Diff").rows.iter().filter(|row| row.contains("┃ ")).count();
    assert!(
        comment_rows >= 2,
        "expected open inline comment to wrap across at least 2 rows:\n{screen}"
    );

    // Yanking the comment folds it back to a single line.
    app.keys(["cy"]).await;
    let screen = app.screen();
    let yanked_rows = screen.pane("Diff").rows.iter().filter(|row| row.contains("┃ ")).count();
    assert_eq!(yanked_rows, 1, "expected yanked comment to stay folded:\n{screen}");
}

/// Token selection highlights tokens that land on wrapped continuation rows past the single-row column width.
#[tokio::test(flavor = "multi_thread")]
async fn tokens_on_wrapped_continuation_rows_render_highlighted() {
    let line =
        "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma tail_token\n";
    let repo = one_file("f.rs", line);
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(110, 25);

    // Move to the file, hunk, line, then token level and jump to the last token (`tail_token`) on a continuation row.
    app.keys(["l", "j", "lll", "z", "e", "<esc>"]).await;

    let style = app
        .style_of("tail_token")
        .expect("tail_token renders on a wrapped continuation row");
    assert!(
        style.add_modifier.contains(Modifier::REVERSED),
        "expected tail_token to have SELECTED_TOKEN reversed style, got {style:?}:\n{}",
        app.screen()
    );
}

/// Clicking a wrapped continuation row selects its logical line and side, and clicking rows below a wrapped line
/// accounts for the extra visual rows above them.
#[tokio::test(flavor = "multi_thread")]
async fn mouse_click_on_wrapped_continuation_rows_hits_the_right_line_and_side() {
    let old = indoc! {r#"
        fn top() {}
        let old_alpha = compute(one_arg, two_arg, three_arg, four_arg, old_tail_marker);
        fn bottom_marker() {}
    "#};
    let new = indoc! {r#"
        fn top() {}
        let new_alpha = compute(one_arg, two_arg, three_arg, four_arg, five_arg, six_arg, seven_arg, new_tail_marker);
        fn bottom_marker() {}
    "#};
    let repo = rust_change(old, new);
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(190, 25);
    app.keys(["l", "j", "l"]).await;

    // Click the wrapped continuation of the old side (`old_tail_marker`).
    app.click_on("old_tail_marker").await;
    assert_eq!(
        app.head_path().steps.last(),
        Some(&PathStep::Line {
            side: Side::Old,
            number: LineNumber::new(2),
        }),
        "{}",
        app.screen()
    );

    // Click the wrapped continuation of the new side (`new_tail_marker`).
    app.click_on("new_tail_marker").await;
    assert_eq!(
        app.head_path().steps.last(),
        Some(&PathStep::Line {
            side: Side::New,
            number: LineNumber::new(2),
        }),
        "{}",
        app.screen()
    );

    // Click the line below the multi-row wrapped pair (`bottom_marker`).
    app.click_on("bottom_marker").await;
    assert_eq!(
        app.head_path().steps.last(),
        Some(&PathStep::Line {
            side: Side::New,
            number: LineNumber::new(3),
        }),
        "{}",
        app.screen()
    );
}

/// View mode scrolls by visual rows (stepping through a wrapped line's `sub_row`s), keeps the comment editor clear of
/// wrapped selected rows, and preserves the anchored line when toggling wrap or resizing.
#[tokio::test(flavor = "multi_thread")]
async fn view_mode_scrolls_by_visual_rows_and_keeps_anchor_across_wrap_toggle_and_resize() {
    let mut content = String::new();
    for i in 1..=12 {
        content.push_str(&format!(
            "let line_{i:02} = long_call(first_param_{i}, second_param_{i}, third_param_{i}, fourth_param_{i}, fifth_param_{i});\n"
        ));
    }
    let repo = one_file("f.rs", &content);
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(110, 24);
    app.keys(["l", "j", "ll"]).await;

    // Opening the comment editor on a wrapped line leaves all of the line's wrapped visual rows uncovered.
    app.keys(["cc"]).await;
    let screen = app.screen();
    assert!(
        screen.contains("line_01") && screen.contains("fifth_param_1"),
        "comment editor must not cover the wrapped selected line:\n{screen}"
    );
    app.keys(["<esc>"]).await;

    // Shrink to a short viewport: hunk header is row 0 (height 1) and `line_01` is row 1 (height >= 2), so scrolling
    // down 2 visual rows lands inside `line_01` at `sub_row: 1` and puts its continuation at the top of the diff pane.
    app.resize(110, 14);
    assert_eq!(app.state().scrolls().diff_scroll(), DiffScroll { row: 0, sub_row: 0 });
    app.keys(["z", "j", "j", "<esc>"]).await;
    assert_eq!(app.state().scrolls().diff_scroll(), DiffScroll { row: 1, sub_row: 1 });
    assert!(
        app.screen().pane("Diff").rows[0].starts_with("    ↪┊ "),
        "top screen row should be the continuation of line_01:\n{}",
        app.screen()
    );

    // Unwrapping or widening while scrolled inside `sub_row > 0` in free scroll keeps `line_01` on screen rather than
    // overshooting past it.
    app.keys([" w"]).await;
    assert!(
        app.position_of("line_01").is_some(),
        "unwrapping from sub_row > 0 must not push the anchored line off-screen:\n{}",
        app.screen()
    );
    app.keys([" w"]).await;
    app.keys(["z", "j", "j", "<esc>"]).await;
    app.resize(260, 14);
    assert!(
        app.position_of("line_01").is_some(),
        "widening from sub_row > 0 must not push the anchored line off-screen:\n{}",
        app.screen()
    );

    // Move selection down to `line_06` and verify toggling wrap keeps it on the exact same screen row.
    app.resize(110, 14);
    app.keys(["j", "j", "j", "j", "j"]).await;
    let before = app.position_of("line_06").expect("line_06 is visible");

    app.keys([" w"]).await;
    let unwrapped = app
        .position_of("line_06")
        .expect("line_06 stays visible after unwrapping");
    assert_eq!(
        unwrapped.y, before.y,
        "unwrapping keeps anchored line on its screen row"
    );

    app.keys([" w"]).await;
    let rewrapped = app
        .position_of("line_06")
        .expect("line_06 stays visible after re-wrapping");
    assert_eq!(
        rewrapped.y, before.y,
        "re-wrapping keeps anchored line on its screen row"
    );
}

/// A zero-width character sitting right at the column edge of a wrapped row must not panic or overwrite the diff
/// pane's right border.
#[tokio::test(flavor = "multi_thread")]
async fn zero_width_character_at_wrap_edge_preserves_right_border() {
    let line = format!("{}\u{200b}after_zwsp\n", "a".repeat(51));
    let repo = one_file("f.rs", &line);
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(110, 20);
    app.keys(["l", "j", "l"]).await;

    let cells = app.cells();
    let right_border_x = cells[0].len() - 1;
    for (y, row) in cells.iter().enumerate().take(18).skip(1) {
        let symbol = row[right_border_x].0.as_str();
        assert!(
            matches!(symbol, "│" | "┃" | "◀"),
            "right border cell at ({right_border_x}, {y}) corrupted with {symbol:?}:\n{}",
            app.screen()
        );
    }
}

/// A single line exceeding `MAX_WRAP_ROWS` caps at 64 visual rows with `…` on the 64th row, displays a scrollbar even
/// though logical row count fits in the viewport, and keeps `z z` within `z t..=z b`.
#[tokio::test(flavor = "multi_thread")]
async fn capped_wrapped_line_shows_scrollbar_ellipsis_and_bounded_middle_alignment() {
    let huge = format!("{}\nfn after_huge() {{}}\n", "x".repeat(20_000));
    let repo = one_file("huge.rs", &huge);
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(110, 14);
    app.keys(["l", "j", "ll"]).await;

    // Logical row count (3) <= viewport height (11), yet the wrapped line overflows, so the scrollbar thumb renders.
    let cells = app.cells();
    let right_border_x = cells[0].len() - 1;
    let has_thumb = cells[1..12].iter().any(|row| row[right_border_x].0 == "┃");
    assert!(
        has_thumb,
        "expected scrollbar thumb on overflowing wrapped diff:\n{}",
        app.screen()
    );

    // `z z` on a >viewport-height wrapped line must not scroll past `z b`.
    app.keys(["z", "b"]).await;
    let bottom = app.state().scrolls().diff_scroll();
    app.keys(["z"]).await;
    let middle = app.state().scrolls().diff_scroll();
    app.keys(["t", "<esc>"]).await;
    let top = app.state().scrolls().diff_scroll();
    assert!(
        top <= middle && middle <= bottom,
        "expected top <= middle <= bottom, got {top:?}, {middle:?}, {bottom:?}"
    );

    // Scrolling to the bottom of the capped line reveals `…` on its 64th visual row followed by `after_huge`.
    app.keys(["z", "b", "j", "<esc>"]).await;
    let screen = app.screen();
    assert!(
        screen.pane("Diff").rows.iter().any(|row| row.contains("xxx…")),
        "expected ellipsis on 64th wrapped row:\n{screen}"
    );
    assert!(
        screen.contains("after_huge"),
        "line after capped row should follow immediately:\n{screen}"
    );
}

/// Deleting a multi-line comment above a wrapped code line invalidates the diff height cache when the layout shifts,
/// so clicking a row below the shifted wrapped line still selects the exact clicked line.
#[tokio::test(flavor = "multi_thread")]
async fn deleting_comment_above_wrapped_line_invalidates_height_cache_for_click() {
    let content = indoc! {r#"
        let line_1 = 1;
        let line_2 = very_long_call(alpha_one, beta_two, gamma_three, delta_four, epsilon_five);
        let line_3 = target_marker;
        let line_4 = after_target;
    "#};
    let repo = one_file("f.rs", content);
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(110, 25);
    app.keys(["l", "j", "ll"]).await;

    // Add a 5-line comment on line 1 (above the wrapped line 2) and a comment on line 3.
    app.keys(["cc", "c1<c-j>c2<c-j>c3<c-j>c4<c-j>c5", "<enter>"]).await;
    app.keys(["j", "j", "cc", "on line 3", "<enter>"]).await;

    // Select both comments via the Comments list and delete them together, shifting logical rows while `position` is
    // below `scroll.row` (so `anchor()` queries heights right before `update_layout()` rebuilds shifted rows).
    app.keys(["sc", "v", "j", "cd"]).await;

    app.click_on("target_marker").await;
    assert_eq!(
        app.head_path().steps.last(),
        Some(&PathStep::Line {
            side: Side::New,
            number: LineNumber::new(3),
        }),
        "clicking target_marker after deleting comments above a wrapped line must hit line 3:\n{}",
        app.screen()
    );
}

/// Cycling split mode (`<space>v`) while wrapping is on requests syntax highlights immediately for deeper chunks that
/// become visible as lines widen and unwrap.
#[tokio::test(flavor = "multi_thread")]
async fn cycling_split_mode_requests_highlights_for_newly_exposed_chunks() {
    let mut old = String::new();
    for i in 1..=96 {
        old.push_str(&format!(
            "// line {i:03} padding padding padding padding padding padding padding padding padding padding padding padding padding\n"
        ));
    }
    for i in 97..=115 {
        old.push_str(&format!("fn func_{i:03}() {{ let v = {i}; }}\n"));
    }

    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[("f.rs", Some(&old))]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(&[&trunk], "delete f.rs", &[("f.rs", None)]);
    repo.edit(&commit);

    let mut app = TestApp::launch(repo.root()).await;
    // Wide enough for split view (lines wrap to ~3 rows in the left half, fit on 1 row in inline view).
    app.resize(200, 19);
    app.keys(["l", "j", "ll"]).await;

    // Scroll to row 83 (`zt`), where split view's wrapped lines stop before chunk 3 (rows 96..115).
    for _ in 0..82 {
        app.keys(["j"]).await;
    }
    app.keys(["z", "t", "<esc>"]).await;

    // Switch Auto -> Inline (`<space>v`): lines unwrap, immediately exposing chunk 3 (`func_097..`), which must be
    // requested immediately rather than stalling idle until the Hold timer expires.
    app.keys_ahead(" v");
    assert!(
        app.state().panes_draw_complete() || !app.session.is_idle(),
        "switching split mode must immediately request highlights for newly exposed rows"
    );
    app.settle().await;
    assert!(
        app.state().panes_draw_complete(),
        "diff pane should complete drawing after `<space>v`:\n{}",
        app.screen()
    );
    assert!(
        app.screen().contains("func_097"),
        "expected unwrapped inline view to reveal func_097:\n{}",
        app.screen()
    );
}
