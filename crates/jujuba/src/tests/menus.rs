use itertools::Itertools as _;
use rstest::rstest;

use super::TestApp;

use super::support::*;

/// The `?` menu acts on the keys that it lists, so `v`, which it lists as closing extend mode, closes extend mode with
/// the menu.
#[tokio::test(flavor = "multi_thread")]
async fn v_in_the_keymaps_menu_closes_extend_mode() {
    let repo = stack();
    let mut app = TestApp::launch(repo.root()).await;

    app.keys(["v?v"]).await;

    assert_eq!(statusline_modes(&mut app), "NORMAL", "{}", app.screen());
}

/// The `?` menu lists what each key of the modes under it means where the focus is, and leaves out a key whose actions
/// don't apply there, such as the keys that change the review while the panes show a version of a commit.
#[rstest]
#[case::files_pane("jl", "enter", Some("Open folder"))]
#[case::diff_pane("jll", "enter", None)]
#[case::full_commit("j", "esc", None)]
#[case::version("jse\r", "esc", Some("Close"))]
#[case::mark_on_a_version("jse\r", "r", None)]
#[case::comments_on_a_version("jse\r", "c", None)]
#[case::undo_on_a_version("jse\r", "u", None)]
#[case::list("su", "enter", Some("Go to items"))]
#[case::settings_in_a_list("su", "space", None)]
#[case::comments_list("jljjllccNote\rsc", "y", Some("Yank and mark sent"))]
#[case::mark_in_the_comments_list("jljjllccNote\rsc", "r", None)]
#[case::search_in_the_search_list("s/", "/", None)]
#[tokio::test(flavor = "multi_thread")]
async fn the_keymaps_menu_lists_what_each_key_means_where_the_focus_is(
    #[case] keys: &str,
    #[case] key: &str,
    #[case] label: Option<&str>,
) {
    let repo = round_trips();
    let mut app = TestApp::launch(repo.root()).await;
    // The menu lists all its keys in one column.
    app.resize(160, 80);
    press(&mut app, keys).await;

    app.keys(["?"]).await;

    let rows = menu_rows(&mut app, "Keymaps");
    assert!(!rows.is_empty(), "{}", app.screen());
    let listed = rows
        .iter()
        .find(|(keys, _)| keys.split(", ").contains(&key))
        .map(|(_, label)| label.as_str());
    assert_eq!(listed, label, "{}", app.screen());
}

/// The settings list only the settings of the pane with the focus, and the panes menu.
#[rstest]
#[case::stack_pane("", "b, h, B, w, p")]
#[case::files_pane("l", "t, p")]
#[case::diff_pane("ll", "d, v, p")]
#[tokio::test(flavor = "multi_thread")]
async fn the_settings_list_those_of_the_pane_with_the_focus(#[case] keys: &str, #[case] settings: &str) {
    let repo = round_trips();
    let mut app = TestApp::launch(repo.root()).await;
    press(&mut app, keys).await;

    app.keys([" "]).await;

    let rows = menu_rows(&mut app, "Settings");
    assert_eq!(
        rows.iter().map(|(keys, _)| keys).join(", "),
        settings,
        "{}",
        app.screen()
    );
}

/// The rows of the panel of the menu `name`, each as its keys, such as `j, down`, and its label.
fn menu_rows(app: &mut TestApp, name: &str) -> Vec<(String, String)> {
    app.screen()
        .pane(name)
        .rows
        .iter()
        .filter_map(|row| {
            let (keys, label) = row.trim().split_once("  ")?;
            Some((keys.to_owned(), label.trim().to_owned()))
        })
        .collect()
}
