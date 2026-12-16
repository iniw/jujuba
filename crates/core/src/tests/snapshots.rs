//! How the screen looks in representative states, as `insta` snapshots of [`TestApp::screen`] that `cargo insta review`
//! updates when the look changes on purpose. Following the data-boundary testing split of [`super`], what the app does
//! is checked against its domain [`models`](crate::models) and viewport pane projections in the other test modules so
//! visual changes only update these snapshots.

use super::{TestApp, support::*};

/// The stack, files and diff panes of one commit, with the hunks inline, as a screen of the default size shows them.
#[tokio::test(flavor = "multi_thread")]
async fn the_panes_of_a_commit() {
    let repo = series();
    let mut app = TestApp::launch(repo.root()).await;
    // The third commit, under the empty working-copy commit, changes two files.
    app.keys(["kk"]).await;
    insta::assert_snapshot!("commit", app.screen());

    // In a hunk, the diff pane shows the file alone, and the statusline shows the path to the hunk.
    app.keys(["ljl"]).await;
    insta::assert_snapshot!("hunk", app.screen());
}

/// A wide screen shows the hunks side by side, and a narrow one cuts the headers and the rows.
#[tokio::test(flavor = "multi_thread")]
async fn the_panes_at_other_sizes() {
    let repo = series();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["kkljl"]).await;

    app.resize(200, 30);
    insta::assert_snapshot!("side_by_side", app.screen());

    app.resize(60, 20);
    insta::assert_snapshot!("narrow", app.screen());
}

/// The list panel shows each kind of list in its own columns.
#[tokio::test(flavor = "multi_thread")]
async fn the_lists() {
    let repo = rewritten_commit();
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(160, 40);

    app.keys(["sr"]).await;
    insta::assert_snapshot!("unreviewed_list", app.screen());

    app.keys(["<esc>", "H", "l", "j", "l", "cc", "Why 2?", "<enter>"]).await;
    app.keys(["sc"]).await;
    insta::assert_snapshot!("comments_list", app.screen());

    app.keys(["<esc>", "/", "2", "<enter>"]).await;
    insta::assert_snapshot!("search_list", app.screen());
}

/// The overlays draw over the panes: the menu of the keymaps, the search prompt, a picker and the comment editor.
#[tokio::test(flavor = "multi_thread")]
async fn the_overlays() {
    let repo = series();
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(160, 40);

    app.keys(["?"]).await;
    insta::assert_snapshot!("keymap_menu", app.screen());

    app.keys(["<esc>", "/", "fn"]).await;
    insta::assert_snapshot!("search_prompt", app.screen());

    app.keys(["<esc>", " b"]).await;
    insta::assert_snapshot!("branch_picker", app.screen());

    app.keys(["<esc>", "kk", "l", "j", "l", "cc", "A comment"]).await;
    insta::assert_snapshot!("comment_editor", app.screen());
}
