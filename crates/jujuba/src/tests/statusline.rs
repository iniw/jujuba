use std::assert_matches;

use crossterm::event::KeyCode;
use keymap::{Key, ListKind};
use model::RepoPath;
use review::Progress;

use super::{TestApp, support::*};
use crate::{
    Focused, Info, Notice, Pane, Place, Unavailability, Warning,
    models::{PaneModel, PathStep},
};

/// The statusline says why a key that the focused pane or mode binds doesn't apply, and that a key that it doesn't bind
/// isn't mapped, with a pointer to the `?` menu unless a panel already lists the keys. The hunks of the combined diff
/// belong to no one commit, so `r` doesn't mark them in the diff pane, folders are those of the files pane, and a
/// search of the search list's matches would only find them again.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_that_doesnt_apply_says_why() {
    let repo = added_then_removed();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys("o").await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unavailable(
            pressed,
            Unavailability::Only(Place::Files)
        ))) if *pressed == Key::char('o')
    );

    // Both commits, then the first hunk of their file `f`.
    app.keys("zg<esc>vj<esc>ll").await;
    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("f").unwrap()),
            PathStep::Hunk { index: 0, count: 2 },
        ]
    );

    app.keys("r").await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unavailable(
            pressed,
            Unavailability::Only(Place::OneCommitInDiffPane)
        ))) if *pressed == Key::char('r')
    );
    assert_eq!(app.review_progress(), Progress::known(0, 5));

    app.keys("<bs>").await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unavailable(
            pressed,
            Unavailability::Only(Place::FilesPane)
        ))) if *pressed == Key::plain(KeyCode::Backspace)
    );
    // `enter` opens a folder in the files pane and goes to the items in a list.
    app.keys("<enter>").await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::OnlyIn(pressed, places)))
            if *pressed == Key::plain(KeyCode::Enter) && places == &[Place::FilesPane, Place::List]
    );

    app.keys("x").await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unmapped(pressed))) if *pressed == Key::char('x')
    );
    // The panel of a menu or of view mode lists its keys, which don't include `?`.
    for keys in ["s?", "z?"] {
        app.keys(keys).await;
        assert_matches!(
            app.notice(),
            Some(Notice::Warning(Warning::UnmappedInPanel(pressed))) if *pressed == Key::char('?')
        );
    }
    app.keys("<esc>").await;

    app.keys("/l1<enter>/").await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unavailable(
            pressed,
            Unavailability::InSearchResults
        ))) if *pressed == Key::char('/')
    );
    assert_eq!(app.selection().focused, Focused::Pane(Pane::List));
    assert_eq!(app.list_panel().header().kind, ListKind::Search);
}

/// A notice shows until a notice of its level or a higher one replaces it: a warning replaces an info, and an info
/// doesn't replace a warning.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_doesnt_replace_a_notice_of_a_higher_level() {
    let repo = two_files();
    let mut app = TestApp::launch(repo.root()).await;

    app.keys("ze<esc>j").await;
    assert_matches!(app.notice(), Some(Notice::Info(Info::Wrapped("stack"))));
    app.keys("x").await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unmapped(pressed))) if *pressed == Key::char('x')
    );

    app.keys("j").await;

    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unmapped(pressed))) if *pressed == Key::char('x')
    );
}
