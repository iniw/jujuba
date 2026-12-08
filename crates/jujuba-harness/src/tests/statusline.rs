use crossterm::event::KeyCode;

use crate::Harness;

use super::support::*;

/// The statusline says why a key that the focused pane or mode binds doesn't apply, and that a key that it doesn't bind
/// isn't mapped, with a pointer to the `?` menu unless a panel already lists the keys. The hunks of the combined diff
/// belong to no one commit, so `r` doesn't mark them in the diff pane, folders are those of the files pane, and a
/// search of the search list's matches would only find them again.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_that_doesnt_apply_says_why() {
    let repo = added_then_removed();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 40);
    app.keys("o").await;
    let status = statusline(&mut app);
    assert!(status.contains("`o` works only on files"), "{status}");

    // Both commits, then the first hunk of their file `f`.
    press(&mut app, "zg\x1bvj").await;
    app.key(KeyCode::Esc).await;
    app.keys("ll").await;
    assert!(focus_path(&mut app).ends_with("› f › hunk 1/2"), "{}", app.screen());

    app.keys("r").await;
    let status = statusline(&mut app);
    assert!(
        status.contains("`r` works only on one commit in the Diff pane"),
        "{status}"
    );
    assert!(!status.contains("press `?`"), "{status}");
    assert!(app.screen().pane("Stack").header.contains("0/5"), "{}", app.screen());

    app.key(KeyCode::Backspace).await;
    let status = statusline(&mut app);
    assert!(status.contains("`backspace` works only in the Files pane"), "{status}");
    // `enter` opens a folder in the files pane and goes to the items in a list.
    app.key(KeyCode::Enter).await;
    let status = statusline(&mut app);
    assert!(
        status.contains("`enter` works only in the Files pane or in a list"),
        "{status}"
    );

    app.keys("x").await;
    let status = statusline(&mut app);
    assert!(
        status.contains("`x` isn't mapped · press `?` for the available mappings"),
        "{status}"
    );
    // The panel of a menu or of view mode lists its keys, which don't include `?`.
    for keys in ["s?", "z?"] {
        app.keys(keys).await;
        let status = statusline(&mut app);
        assert!(status.contains("`?` isn't mapped"), "{status}");
        assert!(!status.contains("press `?`"), "{status}");
    }
    app.key(KeyCode::Esc).await;

    app.keys("/").await;
    app.type_text("l1").await;
    app.key(KeyCode::Enter).await;
    app.keys("/").await;
    let status = statusline(&mut app);
    assert!(status.contains("`/` doesn't work in the Search list"), "{status}");
    assert_eq!(
        focused_title(&mut app).as_deref(),
        Some("Search"),
        "no search prompt opens: {status}"
    );
}

/// A notice shows until a notice of its level or a higher one replaces it: a warning replaces an info, and an info
/// doesn't replace a warning.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_doesnt_replace_a_notice_of_a_higher_level() {
    let repo = two_files();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 40);

    press(&mut app, "ze\x1bj").await;
    assert!(
        statusline(&mut app).contains("Wrapped around the stack"),
        "{}",
        app.screen()
    );
    app.keys("x").await;
    assert!(statusline(&mut app).contains("`x` isn't mapped"), "{}", app.screen());

    app.keys("j").await;

    assert!(statusline(&mut app).contains("`x` isn't mapped"), "{}", app.screen());
}
