use std::assert_matches;

use keymap::{Key, ListKind};
use model::RepoPath;
use review::Progress;

use super::{TestApp, support::*};
use crate::{
    Focused, Info, Notice, OpenInEditorError, Pane, Unavailability, Warning,
    models::{PaneModel, PathStep},
};

/// The statusline says why a blocked key doesn't apply, silently ignores boundary no-ops, and tells the user when a key
/// isn't mapped (with a pointer to `?` unless a panel already lists its keys).
#[tokio::test(flavor = "multi_thread")]
async fn a_key_that_doesnt_apply_says_why() {
    let repo = added_then_removed();
    let mut app = TestApp::launch(repo.root()).await;

    // Boundary no-ops (`backspace`, `enter` outside a folder, `esc` in normal mode) produce no warning.
    for key in ["<bs>", "<enter>", "<esc>"] {
        app.keys([key]).await;
        assert!(app.notice().is_none(), "`{key}` at boundary warned: {:?}", app.notice());
    }

    // `o` on a commit explains that a file must be selected.
    app.keys(["o"]).await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::CantOpen(OpenInEditorError::NoFile)))
    );

    // Both commits, then the first hunk of their file `f`.
    app.keys(["zg<esc>vj<esc>ll"]).await;
    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("f")),
            PathStep::Hunk { index: 0, count: 2 },
        ]
    );

    // `r` in a multi-commit diff pane explains the constraint, and `[` explains versions need one commit.
    app.keys(["r"]).await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unavailable(
            Unavailability::MarkMultipleCommitsInDiff
        )))
    );
    assert_eq!(app.review_progress(), Progress::known(0, 5));

    app.keys(["["]).await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unavailable(
            Unavailability::VersionsNeedOneCommit
        )))
    );

    // Unmapped keys warn with a pointer to `?`.
    app.keys(["x"]).await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unmapped(pressed))) if *pressed == Key::char('x')
    );
    // The panel of a menu or of view mode lists its keys, which don't include `?`.
    for keys in ["s?", "z?"] {
        app.keys([keys]).await;
        assert_matches!(
            app.notice(),
            Some(Notice::Warning(Warning::UnmappedInPanel(pressed))) if *pressed == Key::char('?')
        );
    }

    // Pane-only movement keys (`h`, `l`, `H`, `L`) in a list tell the user to press `enter`.
    app.keys(["<esc>/l1<enter>l"]).await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unavailable(Unavailability::InList)))
    );
    assert_eq!(app.selection().focused, Focused::Pane(Pane::List));
    assert_eq!(app.list_panel().header().kind, ListKind::Search);

    // `/` inside the search list opens a fresh search prompt in the same scope.
    app.keys(["/l2<enter>"]).await;
    assert_eq!(app.selection().focused, Focused::Pane(Pane::List));
    assert_eq!(app.list_panel().header().kind, ListKind::Search);
    assert!(app.list_panel().len() > 0);
}

/// A notice shows until a notice of its level or a higher one replaces it: a warning replaces an info, and an info
/// doesn't replace a warning.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_doesnt_replace_a_notice_of_a_higher_level() {
    let repo = two_files();
    let mut app = TestApp::launch(repo.root()).await;

    app.keys(["ze<esc>j"]).await;
    assert_matches!(app.notice(), Some(Notice::Info(Info::Wrapped("stack"))));
    app.keys(["x"]).await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unmapped(pressed))) if *pressed == Key::char('x')
    );

    app.keys(["j"]).await;

    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unmapped(pressed))) if *pressed == Key::char('x')
    );
}
