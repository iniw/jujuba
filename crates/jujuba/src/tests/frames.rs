use std::time::Instant;

use crossterm::event::{Event as TerminalEvent, KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use itertools::Itertools as _;
use crate::Event;
use repo_fixture::TestRepo;
use rstest::rstest;

use super::{TestApp, TIMEOUT};

use super::support::*;

#[tokio::test(flavor = "multi_thread")]
async fn every_pane_draws_at_any_size_down_to_one_cell() {
    let repo = rewritten_commit();
    let mut app = TestApp::launch(repo.root()).await;

    let draw_all_sizes = |app: &mut TestApp| {
        for width in (1..=60).step_by(3).chain([1, 2]) {
            for height in [1, 2, 3, 4, 7, 12, 20] {
                app.resize(width, height);
            }
        }
        app.resize(120, 40);
    };
    // The commit, a file, a hunk, the notices of a wrap and of unmapped keys, the comment editor, the comments list and
    // the keymaps menu. In the diff pane's settings menu, `b` works only in the stack pane and `f` isn't mapped, so
    // ` b` and ` f` only close the menu.
    draw_all_sizes(&mut app);
    // `None` is `esc`.
    for keys in [Some("lj"), Some("l"), Some("j"), Some("["), None] {
        match keys {
            Some(keys) => app.keys([keys]).await,
            None => app.key(KeyCode::Esc).await,
        }
        draw_all_sizes(&mut app);
    }
    app.keys(["cc"]).await;
    app.type_text("a comment").await;
    draw_all_sizes(&mut app);
    app.key(KeyCode::Enter).await;
    for keys in [Some("sc"), None, Some(" b"), None, Some(" f"), None, Some("?"), None] {
        match keys {
            Some(keys) => app.keys([keys]).await,
            None => app.key(KeyCode::Esc).await,
        }
        draw_all_sizes(&mut app);
    }
}

/// `esc` and `q` act at once while the keys wait for the files of the selection, and drop the keys that wait: `esc`
/// drops the `j` before it, and `q` quits.
#[tokio::test(flavor = "multi_thread")]
async fn esc_and_q_dont_wait_for_the_files_of_the_selection() {
    let (repo, _) = three_commits();
    let mut app = TestApp::launch(repo.root()).await;

    // The files of every commit, whose listing the app doesn't take until the test settles.
    for code in ['%', 'l', 'j'] {
        key_ahead(&mut app, KeyCode::Char(code));
    }
    key_ahead(&mut app, KeyCode::Esc);
    app.settle().await;
    assert!(focus_path(&mut app).ends_with("› m"), "{}", app.screen());

    for code in ['%', 'l', 'j', 'q'] {
        key_ahead(&mut app, KeyCode::Char(code));
    }
    assert!(app.has_quit());
}

/// The diff pane shows why a worker failed to list the files of a range of several commits, as it does for a version
/// of a commit.
#[tokio::test(flavor = "multi_thread")]
async fn a_range_whose_files_failed_to_list_shows_the_error() {
    let repo = stack();
    let mut app = TestApp::launch(repo.root()).await;

    key_ahead(&mut app, KeyCode::Char('%'));
    let is_listing = |event: &Event| matches!(event, Event::FilesListed { .. });
    let held = hold_events(&mut app, is_listing, is_listing).await;
    let Some(Event::FilesListed { id, .. }) = held.into_iter().next() else {
        unreachable!("`hold_events` returns the listing");
    };
    let error = repo::BackendError::Other("the object is missing".into());
    app.handle(Event::FilesListed { id, result: Err(error) });
    app.settle().await;

    let screen = app.screen();
    assert!(screen.contains("the object is missing"), "{screen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn moving_to_another_file_or_rewriting_the_shown_one_draws_it_with_its_syntax_from_the_first_frame() {
    let repo = rust_files();
    let mut app = TestApp::launch(repo.root()).await;
    let mut frames = Vec::new();
    frames_without_syntax(&mut app, &mut frames);
    assert!(
        frames.is_empty(),
        "the first file shows its syntax once settled:\n{}",
        frames.join("\n")
    );

    // Down the newest commit's description, folder and files to its last file, back up three files, and then between
    // the commits.
    for key in "ljjjjjjkkkhjk".chars() {
        key_ahead(&mut app, KeyCode::Char(key));
        frames_without_syntax(&mut app, &mut frames);
        app.settle_checking(|app| frames_without_syntax(app, &mut frames)).await;
    }

    assert!(
        frames.is_empty(),
        "{} frames without syntax:\n{}",
        frames.len(),
        frames.join("\n")
    );

    // The agent rewrites the first file of the working-copy commit, the newer one, which shows alone.
    press(&mut app, "lzg\x1bjj").await;
    for rewrite in 0..4 {
        let marker = format!("fn rewrite_{rewrite}");
        let above: String = (0..rewrite).map(|line| format!("fn above_{line}() {{}}\n")).collect();
        repo.write(
            "src/f00.rs",
            &format!("{above}{marker}() {{}}\n{}", "fn below() {}\n".repeat(4)),
        );
        app.wait_until_checking(
            |screen| screen.contains(&marker),
            |app| frames_without_syntax(app, &mut frames),
        )
        .await;
    }
    assert!(
        frames.is_empty(),
        "{} frames without syntax after a rewrite:\n{}",
        frames.len(),
        frames.join("\n")
    );
}

/// No key draws a frame less complete than the one before it, while the panes wait for what a worker prepares:
/// - A range of several commits has no entries until a worker lists the files that its commits change together.
/// - Far jumps go from the first file to the last one, back to the description, and to the last file again, and then
///   the user clicks the last file in the files pane.
/// - The evolution list shows the newest version, the one before, and the newest again, the panes then show it, and
///   the full commit comes back. Then the diff pane shows the descriptions of the older commit and the newer one.
///
/// After `setup`, each step presses its keys, where `\r` is `enter` and `\x1b` is `esc`, and checks that the screen
/// shows its text. Then `click` clicks the text and checks that the statusline shows it.
#[rstest]
#[case::selecting_several_commits(three_commits().0, "", &[("vjj", "Files · 3 commits")], None)]
#[case::far_jumps(many_rust_files(), "ljj", &[("zeg\x1bjze\x1b", "› src/f11.rs")], Some("f11.rs"))]
#[case::switching_views(
    rewritten_rust_files(),
    "",
    &[
        ("se", "Diff · Version 3 of 3"),
        ("j", "Diff · Version 2 of 3"),
        ("k", "Diff · Version 3 of 3"),
        ("\r", "Diff · Version 3 of 3"),
        // The description starts after its line number and separator.
        ("\x1bj", "1┊older"),
        ("k", "1┊newer"),
    ],
    None,
)]
#[tokio::test(flavor = "multi_thread")]
async fn a_key_never_draws_a_frame_less_complete_than_the_one_before(
    #[case] repo: TestRepo,
    #[case] setup: &str,
    #[case] steps: &[(&str, &str)],
    #[case] click: Option<&str>,
) {
    let mut app = TestApp::launch(repo.root()).await;
    press(&mut app, setup).await;
    assert_eq!(incompleteness(&mut app), None);

    let mut regressions = Vec::new();
    for (keys, expected) in steps {
        for key in keys.chars() {
            let code = match key {
                '\r' => KeyCode::Enter,
                '\x1b' => KeyCode::Esc,
                key => KeyCode::Char(key),
            };
            press_checking_frames(&mut app, code, &mut regressions).await;
        }
        let screen = app.screen();
        assert!(screen.contains(expected), "after {keys:?}:\n{screen}");
    }
    if let Some(text) = click {
        let position = app.position_of(text).expect("the screen shows the text");
        let mut complete = incompleteness(&mut app).is_none();
        let mut check = |app: &mut TestApp| {
            let incomplete = incompleteness(app);
            if let Some(reason) = &incomplete
                && complete
            {
                regressions.push(format!("after the click, {reason}"));
            }
            complete = incomplete.is_none();
        };
        app.mouse(MouseEventKind::Down(MouseButton::Left), position);
        check(&mut app);
        app.settle_checking(&mut check).await;
        assert!(statusline(&mut app).contains(text), "{}", app.screen());
    }

    assert!(
        regressions.is_empty(),
        "{} frames less complete than the one before:\n{}",
        regressions.len(),
        regressions.join("\n")
    );
}

/// An event that changes nothing asks for no frame: a mouse move, which a terminal reports for every cell that the
/// pointer crosses, and a release of the button.
#[rstest]
#[case::move_(MouseEventKind::Moved)]
#[case::release(MouseEventKind::Up(MouseButton::Left))]
#[tokio::test(flavor = "multi_thread")]
async fn a_mouse_event_that_changes_nothing_draws_no_frame(#[case] kind: MouseEventKind) {
    let repo = stack();
    let mut app = TestApp::launch(repo.root()).await;
    let position = app.expect_position_of("first: add b");

    app.session.handle(Event::Terminal(TerminalEvent::Mouse(MouseEvent {
        kind,
        column: position.x,
        row: position.y,
        modifiers: KeyModifiers::NONE,
    })));

    assert!(!app.session.needs_redraw());
}

/// A wake whose time changes nothing on the screen asks for no frame, but does the work that waited for the time: once
/// the selection rested, the app lists the evolution of its commit ahead of time.
#[tokio::test(flavor = "multi_thread")]
async fn a_wake_that_changes_nothing_on_the_screen_draws_no_frame() {
    let repo = stack();
    let mut app = TestApp::launch(repo.root()).await;
    app.send_key(KeyCode::Char('j'), KeyModifiers::NONE);
    while let Some(event) = tokio::time::timeout(TIMEOUT, app.session.next_event_or_idle())
        .await
        .expect("the work of the key ends in time")
    {
        app.handle_queued(event);
    }

    let wake = app
        .session
        .skip_to_next_timer()
        .expect("the app waits for the selection to rest");
    app.session.handle(wake);

    assert!(!app.session.needs_redraw(), "{}", app.screen());
    assert!(
        !app.session.is_idle(),
        "the app lists the evolution of the selected commit"
    );
}

/// The evolution of the selected commit, and the files of its newest version, which the app lists ahead of time while
/// the selection rests on the commit, show nowhere yet, so their results ask for no frame.
#[tokio::test(flavor = "multi_thread")]
async fn a_listing_ahead_of_time_draws_no_frame() {
    let repo = rewritten_commit();
    let mut app = TestApp::launch(repo.root()).await;

    // A write to the working copy lists the evolution of the selected commit again, and the files of the newest
    // version.
    repo.write("c", "c\n");
    let mut listed = Vec::new();
    while listed.len() < 2 {
        let event = app
            .next_event(Instant::now() + TIMEOUT)
            .await
            .expect("the listings arrive in time");
        let name = match &event {
            Event::EvolutionListed { .. } => "evolution",
            Event::FilesListed { .. } => "files",
            _ => {
                app.handle(event);
                continue;
            }
        };
        app.draw();
        app.session.handle(event);
        listed.push((name, app.session.needs_redraw()));
    }

    listed.sort_unstable();
    assert_eq!(listed, [("evolution", false), ("files", false)], "{}", app.screen());
}

/// A second answer to a listing that the app already received, such as a worker's late answer, changes nothing and
/// asks for no frame.
#[tokio::test(flavor = "multi_thread")]
async fn a_listing_that_the_app_already_took_draws_no_frame() {
    let repo = rewritten_commit();
    let mut app = TestApp::launch(repo.root()).await;

    // A write to the working copy lists the evolution of the selected commit again, and the files of the newest
    // version, which the app prepares.
    repo.write("c", "c\n");
    let (mut files, mut evolution) = (None, None);
    while files.is_none() || evolution.is_none() {
        let event = app
            .next_event(Instant::now() + TIMEOUT)
            .await
            .expect("the listings arrive in time");
        match &event {
            Event::FilesListed { id, .. } => files = Some(*id),
            Event::EvolutionListed { id, .. } => evolution = Some(*id),
            _ => {}
        }
        app.handle(event);
    }
    app.settle().await;
    let (Some(files), Some(evolution)) = (files, evolution) else {
        unreachable!("the loop ends once both arrived");
    };

    app.session.handle(Event::FilesListed {
        id: files,
        result: Err(repo::BackendError::Other("late".into())),
    });
    app.session.handle(Event::EvolutionListed {
        id: evolution,
        result: Ok(Vec::new()),
    });

    assert!(!app.session.needs_redraw(), "{}", app.screen());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_the_agent_adds_shows_complete_in_its_first_frame() {
    let repo = rust_change("fn a() -> u32 { 1 }\n", "fn a() -> u32 { 2 }\n");
    // The commit as a whole, whose new file the diff pane shows.
    let mut app = TestApp::launch(repo.root()).await;
    assert_eq!(incompleteness(&mut app), None);

    let mut regressions = Vec::new();
    let mut complete = true;
    repo.write("src/new.rs", "fn new_file() -> u32 { 3 }\nfn other() {}\n");
    app.wait_until_checking(
        |screen| screen.contains("fn new_file"),
        |app| {
            let incomplete = incompleteness(app);
            if let Some(reason) = &incomplete
                && complete
            {
                regressions.push(reason.clone());
            }
            complete = incomplete.is_none();
        },
    )
    .await;

    assert!(
        regressions.is_empty(),
        "{} frames less complete than the one before:\n{}",
        regressions.len(),
        regressions.join("\n")
    );
}

/// While the diffs of a reload aren't ready, the panes keep the last frame that drew them complete, and they show the
/// new stack in the first frame that draws it complete.
#[tokio::test(flavor = "multi_thread")]
async fn the_panes_keep_their_last_complete_frame_until_a_reload_draws_complete() {
    let repo = rust_change("fn a() -> u32 { 1 }\n", "fn a() -> u32 { 2 }\n");
    let mut app = TestApp::launch(repo.root()).await;
    let before = panes(&mut app);

    repo.write("src/new.rs", "fn new_file() -> u32 { 3 }\n");
    let held = reload_holding_diffs(&mut app).await;
    assert_eq!(panes(&mut app), before);

    // The diffs arrive, and the work that they ask for ends, without the hold's timer.
    for event in held {
        app.handle(event);
    }
    while !app.session.is_idle() {
        if let Some(event) = app.session.next_event_or_idle().await {
            app.handle(event);
        }
    }
    let screen = app.screen();
    assert!(screen.contains("fn new_file"), "{screen}");
    assert_eq!(incompleteness(&mut app), None);
}

/// The screen above the statusline, where the panes are.
fn panes(app: &mut TestApp) -> String {
    let screen = app.screen().to_string();
    let lines = screen.lines().collect_vec();
    lines[..lines.len() - 1].join("\n")
}

/// The panes show what a reload brings, complete or not, once the hold ends, so that a slow diff can't keep them from
/// following the agent.
#[tokio::test(flavor = "multi_thread")]
async fn the_panes_draw_a_reload_whose_diffs_are_late_once_the_hold_ends() {
    let repo = rust_change("fn a() -> u32 { 1 }\n", "fn a() -> u32 { 2 }\n");
    let mut app = TestApp::launch(repo.root()).await;
    let before = panes(&mut app);

    repo.write("src/new.rs", "fn new_file() -> u32 { 3 }\n");
    let _held = reload_holding_diffs(&mut app).await;
    assert_eq!(panes(&mut app), before);

    while app.session.awaits_timer() {
        let event = app.session.skip_to_next_timer().expect("the app waits for a timer");
        app.handle(event);
    }
    let screen = app.screen();
    assert!(screen.contains("new.rs"), "{screen}");
    assert!(incompleteness(&mut app).is_some(), "{screen}");
}

/// While the panes keep an earlier frame, the statusline follows the keys, a menu opens and `esc` closes it, and `q`
/// quits.
#[tokio::test(flavor = "multi_thread")]
async fn the_statusline_and_the_menus_follow_the_keys_while_the_panes_hold() {
    let repo = rust_change("fn a() -> u32 { 1 }\n", "fn a() -> u32 { 2 }\n");
    let mut app = TestApp::launch(repo.root()).await;
    let before = panes(&mut app);
    let path = focus_path(&mut app);

    repo.write("src/new.rs", "fn new_file() -> u32 { 3 }\n");
    let _held = reload_holding_diffs(&mut app).await;
    key_ahead(&mut app, KeyCode::Char('l'));
    assert_eq!(panes(&mut app), before);
    assert_ne!(focus_path(&mut app), path, "{}", app.screen());

    key_ahead(&mut app, KeyCode::Char('s'));
    assert!(app.screen().contains("Lists"), "{}", app.screen());
    key_ahead(&mut app, KeyCode::Esc);
    assert_eq!(panes(&mut app), before);

    key_ahead(&mut app, KeyCode::Char('q'));
    assert!(app.has_quit());
}

/// A click on a pane that keeps an earlier frame does nothing, because the state lays out other rows there.
#[tokio::test(flavor = "multi_thread")]
async fn a_click_on_a_pane_that_keeps_an_earlier_frame_does_nothing() {
    let repo = rust_change("fn a() -> u32 { 1 }\n", "fn a() -> u32 { 2 }\n");
    let mut app = TestApp::launch(repo.root()).await;
    let path = focus_path(&mut app);

    repo.write("src/new.rs", "fn new_file() -> u32 { 3 }\n");
    let _held = reload_holding_diffs(&mut app).await;
    let position = app.position_of("lib.rs").expect("the files pane lists the file");
    app.mouse(MouseEventKind::Down(MouseButton::Left), position);
    app.mouse(MouseEventKind::Up(MouseButton::Left), position);

    assert_eq!(focus_path(&mut app), path, "{}", app.screen());
}
