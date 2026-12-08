use std::assert_matches;

use crossterm::event::KeyCode;
use jujuba::{
    Focused, Info, Notice, Pane, Place, Unavailability, Warning,
    models::{ListPanel, PaneModel, SelectionModel},
};
use keymap::ListKind;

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
    app.keys("o").await;
    assert_matches!(
        app.app().notice(),
        Some(Notice::Warning(Warning::Unavailable(
            pressed,
            Unavailability::Only(Place::Files)
        ))) if *pressed == key(KeyCode::Char('o'))
    );

    // Both commits, then the first hunk of their file `f`.
    press(&mut app, "zg\x1bvj").await;
    app.key(KeyCode::Esc).await;
    app.keys("ll").await;
    assert_eq!(head_after_commit(app.app()), [Step::File("f"), Step::Hunk(0, 2)]);

    app.keys("r").await;
    assert_matches!(
        app.app().notice(),
        Some(Notice::Warning(Warning::Unavailable(
            pressed,
            Unavailability::Only(Place::OneCommitInDiffPane)
        ))) if *pressed == key(KeyCode::Char('r'))
    );
    assert_eq!(app.app().review_progress(), progress(0, 5));

    app.key(KeyCode::Backspace).await;
    assert_matches!(
        app.app().notice(),
        Some(Notice::Warning(Warning::Unavailable(
            pressed,
            Unavailability::Only(Place::FilesPane)
        ))) if *pressed == key(KeyCode::Backspace)
    );
    // `enter` opens a folder in the files pane and goes to the items in a list.
    app.key(KeyCode::Enter).await;
    assert_matches!(
        app.app().notice(),
        Some(Notice::Warning(Warning::OnlyIn(pressed, places)))
            if *pressed == key(KeyCode::Enter) && places == &[Place::FilesPane, Place::List]
    );

    app.keys("x").await;
    assert_matches!(
        app.app().notice(),
        Some(Notice::Warning(Warning::Unmapped(pressed))) if *pressed == key(KeyCode::Char('x'))
    );
    // The panel of a menu or of view mode lists its keys, which don't include `?`.
    for keys in ["s?", "z?"] {
        app.keys(keys).await;
        assert_matches!(
            app.app().notice(),
            Some(Notice::Warning(Warning::UnmappedInPanel(pressed))) if *pressed == key(KeyCode::Char('?'))
        );
    }
    app.key(KeyCode::Esc).await;

    app.keys("/").await;
    app.type_text("l1").await;
    app.key(KeyCode::Enter).await;
    app.keys("/").await;
    assert_matches!(
        app.app().notice(),
        Some(Notice::Warning(Warning::Unavailable(
            pressed,
            Unavailability::InSearchResults
        ))) if *pressed == key(KeyCode::Char('/'))
    );
    assert_eq!(SelectionModel::new(app.app()).focused, Focused::Pane(Pane::List));
    assert_eq!(ListPanel::new(app.app()).header().kind, ListKind::Search);
}

/// A notice shows until a notice of its level or a higher one replaces it: a warning replaces an info, and an info
/// doesn't replace a warning.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_doesnt_replace_a_notice_of_a_higher_level() {
    let repo = two_files();
    let mut app = Harness::launch(repo.root()).await;

    press(&mut app, "ze\x1bj").await;
    assert_matches!(app.app().notice(), Some(Notice::Info(Info::Wrapped("stack"))));
    app.keys("x").await;
    assert_matches!(
        app.app().notice(),
        Some(Notice::Warning(Warning::Unmapped(pressed))) if *pressed == key(KeyCode::Char('x'))
    );

    app.keys("j").await;

    assert_matches!(
        app.app().notice(),
        Some(Notice::Warning(Warning::Unmapped(pressed))) if *pressed == key(KeyCode::Char('x'))
    );
}
