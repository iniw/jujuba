use itertools::Itertools as _;
use keymap::{Menu, Mode};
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

    assert_eq!(app.state().open_modes().collect_vec(), [Mode::Tree]);
    assert!(!app.selection().is_extending);
}

/// The `?` menu lists what each key of the modes under it means where the focus is, and leaves out a key whose actions
/// don't apply there, such as the keys that change the review while the panes show a version of a commit.
#[rstest]
#[case::files_pane(&["j", "l"], "enter", Some("Open folder"))]
#[case::diff_pane(&["j", "l", "l"], "enter", Some("Open folder"))]
#[case::full_commit(&["j"], "esc", Some("Close"))]
#[case::version(&["j", "["], "esc", Some("Close"))]
#[case::mark_on_a_version(&["j", "["], "r", None)]
#[case::comments_on_a_version(&["j", "["], "c", None)]
#[case::undo_on_a_version(&["j", "["], "u", Some("Undo"))]
#[case::list(&["sr"], "enter", Some("Go to items"))]
#[case::version_keys_in_a_list(&["sr"], "[", Some("Older version"))]
#[case::settings_in_a_list(&["sr"], "space", Some("Settings…"))]
#[case::comments_list(&["j", "l", "jj", "ll", "cc", "Note", "<enter>", "sc"], "c", Some("Comments…"))]
#[case::mark_in_the_comments_list(&["j", "l", "jj", "ll", "cc", "Note", "<enter>", "sc"], "r", Some("Toggle reviewed"))]
#[case::search_in_the_search_list(&["s/"], "/", Some("Search"))]
#[tokio::test(flavor = "multi_thread")]
async fn the_keymaps_menu_lists_what_each_key_means_where_the_focus_is(
    #[case] keys: &[&str],
    #[case] key: &str,
    #[case] label: Option<&str>,
) {
    let repo = round_trips();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(keys.iter().copied().chain(["?"])).await;

    let rows = app.menu_rows(Menu::Keymaps);
    assert!(!rows.is_empty());
    let listed = rows
        .iter()
        .find(|row| row.keys.iter().any(|bound| bound.to_string() == key))
        .map(|row| row.label());
    assert_eq!(listed.as_deref(), label);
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
        "b, h, B, w, t, d, v"
    );
}
