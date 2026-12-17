use itertools::Itertools as _;
use jujuba_keymap::{Menu, Mode};
use rstest::rstest;

use super::{TestApp, support::*};

/// The `?` menu acts on the keys that it lists, so `v`, which it lists as closing extend mode, closes extend mode with
/// the menu.
#[tokio::test(flavor = "multi_thread")]
async fn v_in_the_keymaps_menu_closes_extend_mode() {
    let repo = stack();
    let mut app = TestApp::launch(repo.root()).await;

    app.keys([
        // Lock the anchor, open the keymaps menu, and press `v` inside it.
        "v", "?", "v",
    ])
    .await;

    assert_eq!(app.state().modes().iter().collect_vec(), [Mode::Tree]);
    assert!(!app.is_extending());
}

/// The `?` menu lists every key of the modes under it—grouped by category—even when a key is currently blocked (in
/// which case it stays in place with `available: false` and renders dimmed).
#[rstest]
#[case::files_pane(&["j", "l"], "enter", "Open folder", true)]
#[case::diff_pane(&["j", "l", "l"], "enter", "Open folder", true)]
#[case::full_commit(&["j"], "esc", "Close", true)]
#[case::full_commit_newer_version(&["j"], "]", "Next version", true)]
#[case::full_commit_full_commit(&["j"], "}", "Exit", true)]
#[case::version_esc(&["j", "["], "esc", "Close", true)]
#[case::mark_on_a_version(&["j", "["], "r", "Toggle reviewed", false)]
#[case::comments_on_a_version(&["j", "["], "c", "Comments…", false)]
#[case::undo_on_a_version(&["j", "["], "u", "Undo", true)]
#[case::list_enter(&["sr"], "enter", "Go to items", true)]
#[case::list_pane_nav_dimmed(&["sr"], "l", "Next scope", false)]
#[case::list_arrow_nav_dimmed(&["sr"], "right", "Next scope", false)]
#[case::version_keys_in_a_list(&["sr"], "[", "Previous version", true)]
#[case::settings_in_a_list(&["sr"], "space", "Settings…", true)]
#[case::comments_list(&["j", "l", "jj", "ll", "cc", "Note", "<enter>", "sc"], "c", "Comments…", true)]
#[case::mark_in_the_comments_list(&["j", "l", "jj", "ll", "cc", "Note", "<enter>", "sc"], "r", "Toggle reviewed", true)]
#[case::search_in_the_search_list(&["s/"], "/", "Search", true)]
#[case::versions_on_multiple_commits(&["%"], "[", "Previous version", false)]
#[tokio::test(flavor = "multi_thread")]
async fn the_keymaps_menu_lists_all_keys_with_their_availability(
    #[case] keys: &[&str],
    #[case] key: &str,
    #[case] label: &str,
    #[case] available: bool,
) {
    let repo = round_trips();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(keys.iter().copied().chain(["?"])).await;

    let rows = app.menu_rows(Menu::Keymaps);
    assert!(!rows.is_empty());
    let row = rows
        .iter()
        .find(|row| row.keys.iter().any(|bound| bound.to_string() == key))
        .unwrap_or_else(|| panic!("expected `{key}` in `?` menu"));
    assert_eq!(row.label(), label);
    assert_eq!(row.available, available);
}

/// Blocked keys in `?` render dimmed while available keys render normally, and shorter terminals wrap sections into
/// multiple columns without orphaning a category header at the bottom of a column.
#[tokio::test(flavor = "multi_thread")]
async fn blocked_keys_render_dimmed_and_short_screens_keep_headers_with_their_rows() {
    use ratatui::style::Color;

    let repo = round_trips();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["j", "[", "?"]).await;

    assert_eq!(
        app.style_of("Toggle reviewed").and_then(|s| s.fg),
        Some(Color::DarkGray)
    );
    assert_eq!(app.style_of("Undo").and_then(|s| s.fg), Some(Color::Reset));

    // On a 22-row screen, the `?` menu splits across columns without putting any category header on its last body row.
    app.resize(160, 22);
    let screen = app.screen().to_string();
    let last_body_row = screen
        .lines()
        .rev()
        .nth(2)
        .expect("screen has a body row above the bottom border and statusline");
    for heading in [
        "Movement ──",
        "Review ──",
        "Evolution ──",
        "Lists ──",
        "View ──",
        "General ──",
    ] {
        assert!(
            !last_body_row.contains(heading),
            "orphaned heading `{heading}` on last row:\n{screen}"
        );
    }
}

/// The settings menu lists every setting regardless of which pane or list has the focus.
#[rstest]
#[case::stack_pane(&[])]
#[case::files_pane(&["l"])]
#[case::diff_pane(&["l", "l"])]
#[case::unreviewed_list(&["sr"])]
#[tokio::test(flavor = "multi_thread")]
async fn the_settings_list_all_settings_from_every_pane_and_list(#[case] keys: &[&str]) {
    let repo = round_trips();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(keys.iter().copied().chain([" "])).await;

    let rows = app.menu_rows(Menu::Settings);
    assert_eq!(
        rows.iter()
            .map(|row| row.keys.iter().map(ToString::to_string).join(", "))
            .join(", "),
        "b, h, B, W, t, d, v, w"
    );
}
