use crossterm::event::KeyCode;
use itertools::Itertools as _;
use ratatui::style::{Color, Style};
use repo_fixture::TestRepo;
use rstest::rstest;

use crate::Harness;

use super::support::*;

#[tokio::test(flavor = "multi_thread")]
async fn opening_a_repository_shows_its_stack() {
    let repo = stack();

    let mut app = Harness::launch(repo.root()).await;
    let screen = app.screen();

    assert!(screen.contains("first: add b"), "{screen}");
    assert!(screen.contains("second: add c"), "{screen}");
    assert!(
        screen.pane("Stack").rows.iter().all(|row| !row.contains("trunk")),
        "{screen}"
    );

    // The diff pane shows the newest commit: its description, then its file with its hunk.
    assert!(shows_entry(&screen, "src/c.rs"), "{screen}");
    assert!(screen.contains("@@ -0,0 +1,1 @@"), "{screen}");
    assert!(
        screen
            .line_with("+fn c() {}")
            .is_some_and(|line| line.contains("1┊+fn c")),
        "{screen}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn movements_walk_the_review_tree() {
    let repo = stack();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 30);

    // The app starts on the newest commit. `l` enters its description, `j` goes to its file, `l` to the file's hunk.
    app.keys("ljl").await;
    let screen = app.screen();

    assert!(screen.contains("› src/c.rs › hunk 1/1"), "{screen}");

    // `j` on the last hunk of the selected file wraps around to the first, and says so.
    app.keys("j").await;
    let screen = app.screen();
    assert!(
        screen.contains("› src/c.rs › hunk 1/1") && screen.contains("Wrapped around the diff"),
        "{screen}"
    );

    // `h` goes back to the folder `src/` in the files pane, the first `j` to `c.rs`, its last entry, and the second
    // around to the first.
    app.keys("hjj").await;
    assert!(
        statusline(&mut app).contains("Wrapped around the files"),
        "{}",
        app.screen()
    );

    // At the commit level, `j` goes to the older commit, and from the last commit around to the first.
    app.keys("hj").await;
    assert!(
        focused_commit_row(&mut app).contains("first: add b"),
        "{}",
        app.screen()
    );
    // From the last commit, `j` goes around to the newest commit.
    app.keys("j").await;
    assert!(
        focused_commit_row(&mut app).contains("second: add c")
            && statusline(&mut app).contains("Wrapped around the stack"),
        "{}",
        app.screen()
    );
}

/// An action followed by its opposite comes back to the exact screen and state from before it, from every pane and
/// level, in extend mode, in a list, and on one commit or several. Each pair is the keys of an action and of its
/// opposite, after keys that lead to the state where the pair starts, if any. The test skips a pair when a key of its
/// action changes nothing, such as `h` in the stack pane, or `space` in a list, where `space` works only in the panes,
/// and when the whole action changes nothing, such as `space` then `b` in the files pane, where `b` works only in the
/// stack pane and only closes the menu. In extend mode, an action that moves the focus to another pane or list closes
/// extend mode, so `v` after its opposite opens extend mode again, on the range that stayed selected. The fixture fits
/// in every pane, so no key scrolls one.
#[rstest]
#[case::stack_pane("j", StartingState::Normal)]
#[case::stack_pane_several_commits("%", StartingState::Range)]
#[case::stack_pane_extending("vj", StartingState::Extend)]
#[case::files_pane_description("jl", StartingState::Normal)]
#[case::files_pane_folder("jlj", StartingState::Normal)]
#[case::files_pane_closed_folder("jlj\x7f", StartingState::Normal)]
#[case::files_pane_file("jljj", StartingState::Normal)]
#[case::files_pane_extending("jljjvj", StartingState::Extend)]
#[case::files_pane_several_commits("%lj", StartingState::Normal)]
#[case::diff_pane_description("jll", StartingState::Normal)]
#[case::diff_pane_description_line("jlllj", StartingState::Normal)]
#[case::diff_pane_hunk("jljjlj", StartingState::Normal)]
#[case::diff_pane_line("jljjll", StartingState::Normal)]
#[case::diff_pane_token("jljjlll", StartingState::Normal)]
#[case::diff_pane_extending_hunks("jljjlvj", StartingState::Extend)]
#[case::diff_pane_extending_lines("jljjllvj", StartingState::Extend)]
#[case::diff_pane_several_commits("%lljj", StartingState::Normal)]
#[case::unreviewed_list_on_its_first_item("su", StartingState::List)]
#[case::unreviewed_list("jljjlsuj", StartingState::List)]
#[case::comments_list("jljjllccNote\rsc", StartingState::List)]
#[case::evolution_list("jse", StartingState::List)]
#[case::version("jse\r", StartingState::Version)]
#[case::interdiff_pane("jse\rljl", StartingState::Normal)]
#[tokio::test(flavor = "multi_thread")]
async fn an_action_then_its_opposite_comes_back_to_where_it_started(#[case] start: &str, #[case] state: StartingState) {
    let moves = [("j", "k"), ("k", "j")];
    let pairs = [
        ("", "l", "h"),
        ("", "h", "l"),
        ("", "hh", "ll"),
        ("", "H", "L"),
        ("", "L", "H"),
        ("", "v", "v"),
        ("", "s", ESC),
        ("", "z", ESC),
        ("", "/", ESC),
        ("", "/b", ESC),
        ("", "?", ESC),
        ("", "cc", ESC),
        ("", " ", ESC),
        ("", " p", "\x1b\x1b"),
        ("", " b", ESC),
        ("", " h", ESC),
        ("", " B", ESC),
        ("", " w", ESC),
        ("", " t", " t"),
        ("", " v", " v v"),
        ("", " ps", " ps"),
        ("", " pf", " pf"),
        ("", "r", "u"),
        ("r", "u", "U"),
        ("ru", "U", "u"),
        ("", "d", "u"),
        ("d", "u", "U"),
        ("", "y", "u"),
        ("y", "u", "U"),
    ];
    // `j` and `k` from several nodes outside extend mode move from the head and drop the rest, and from a version at
    // the commit level, they move to another commit and drop the version, which no key brings back.
    let moves = moves
        .into_iter()
        .filter(|_| !matches!(state, StartingState::Range | StartingState::Version))
        .map(|(action, opposite)| ("", action, opposite));
    // `esc` in a list returns to where the list opened and gives the list back the place that it had then, so no key
    // comes back to where `esc` left. The pairs that open a list and then press `esc` check it from the other side.
    // Outside extend mode and lists, `esc` changes nothing.
    let escape = [("", ESC, "v")]
        .into_iter()
        .filter(|_| matches!(state, StartingState::Extend));
    // Opening a list over another open list and pressing `esc` returns to the outer list. From the tree, `esc` keeps
    // the opened list shown in the list panel.
    let nested_lists = [("", "su", ESC), ("", "sc", ESC), ("", "se", ESC), ("", "s/", ESC)]
        .into_iter()
        .filter(|_| matches!(state, StartingState::List));
    // `enter` in a list goes to its items rather than opening a folder.
    let folders = [("", "\r", "\x7f")]
        .into_iter()
        .filter(|_| !matches!(state, StartingState::List));

    let repo = round_trips();
    let launch = async || {
        let mut app = Harness::launch(repo.root()).await;
        app.resize(120, 60);
        press(&mut app, start).await;
        app
    };
    let mut app = launch().await;
    let mut failures = Vec::new();
    for (setup, action, opposite) in moves.chain(escape).chain(nested_lists).chain(folders).chain(pairs) {
        let start = match setup.is_empty() {
            true => None,
            false => Some(RoundTrip::of(&mut app).await),
        };
        press(&mut app, setup).await;
        let before = RoundTrip::of(&mut app).await;
        // A setup that changes nothing, such as a key that doesn't apply where the focus is, leaves no state for the
        // pair to start from.
        if start.is_some_and(|start| start == before) {
            continue;
        }
        let extending = statusline_modes(&mut app).contains("EXTEND");
        let focus = focused_title(&mut app);
        let mut changes = true;
        let mut last = RoundTrip::of(&mut app).await;
        for key in action.chars() {
            press(&mut app, &key.to_string()).await;
            let now = RoundTrip::of(&mut app).await;
            changes &= now != last;
            last = now;
        }
        if !changes || last == before {
            if !setup.is_empty() || last != before {
                app = launch().await;
            }
            continue;
        }
        let modes = statusline_modes(&mut app);
        // The search prompt covers the statusline, which then shows no modes.
        let closed_extend_mode = extending
            && modes.ends_with("NORMAL")
            && !modes.contains("EXTEND")
            && !modes.starts_with("INSERT")
            && focused_title(&mut app) != focus;
        press(&mut app, opposite).await;
        if closed_extend_mode {
            press(&mut app, "v").await;
        }
        let after = RoundTrip::of(&mut app).await;

        if after != before {
            failures.push(format!(
                "{action:?} then {opposite:?}{}:\n{}",
                if after.state == before.state {
                    ""
                } else {
                    ", and the state differs"
                },
                before.difference(&after),
            ));
        }
        // A setup leaves the app elsewhere, and so does a failed pair.
        if !setup.is_empty() || after != before {
            app = launch().await;
        }
    }

    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Where a starting point of [`an_action_then_its_opposite_comes_back_to_where_it_started`] leaves the app.
#[derive(Clone, Copy)]
enum StartingState {
    /// One node selected, outside extend mode.
    Normal,

    /// Several nodes selected, outside extend mode.
    Range,

    Extend,

    /// A list open.
    List,

    /// A version of a commit selected at the commit level, outside lists.
    Version,
}

/// What an action and its opposite must leave as it was: the screen, with the style of each cell, and the view state
/// that the app saved, which holds the selection with its positions below the level, the open list and the settings.
#[derive(PartialEq, Eq)]
struct RoundTrip {
    /// The cells of the screen, by row.
    rows: Vec<Vec<(String, Style)>>,

    state: Option<Vec<u8>>,
}

impl RoundTrip {
    /// The screen and the view state, once the timers ran out, because a notice that shows for a while is a message
    /// rather than state.
    async fn of(app: &mut Harness) -> Self {
        // `settle` skips only the timers that the app waits for, which a notice's timer isn't. The loop ends because
        // each timer fires once.
        while let Some(event) = app.session.skip_to_next_timer() {
            app.handle(event);
            app.settle().await;
        }

        Self {
            rows: app.cells(),
            state: saved_view_state(app).await,
        }
    }

    /// The rows of `self` and `other` that differ, by their texts.
    fn difference(&self, other: &Self) -> String {
        let text = |row: &[(String, Style)]| row.iter().map(|(symbol, _)| symbol.as_str()).collect::<String>();
        self.rows
            .iter()
            .zip(&other.rows)
            .enumerate()
            .filter(|(_, (before, after))| before != after)
            .map(|(number, (before, after))| {
                format!(
                    "  row {number}\n    before: {}\n    after:  {}",
                    text(before).trim_end(),
                    text(after).trim_end()
                )
            })
            .join("\n")
    }
}

/// Extend mode moves the far end of the range of the pane or the list with the focus, and each of them holds a range of
/// its own, so a move of the focus to another one closes extend mode, also when the focus comes back. A move between
/// the levels of the diff pane keeps the focus in the pane, and extend mode with it. An undo goes back to the focus and
/// the extend mode of the place where the user acted. A pick in a picker moves the selection to the picked entry, or to
/// the new range, so it closes extend mode too.
#[rstest]
#[case::files_pane_to_stack_pane("jljjvj", "h", "Stack", "NORMAL")]
#[case::back_to_the_files_pane("jljjvj", "hl", "Files", "NORMAL")]
#[case::diff_pane_lines_to_hunks("jljjllvj", "h", "Diff", "EXTEND ‹ NORMAL")]
#[case::stack_pane_to_a_list_and_back("vj", "su\x1b", "Stack", "NORMAL")]
#[case::undo_in_another_pane("jljjvjrhvj", "u", "Files", "EXTEND ‹ NORMAL")]
#[case::pick("v", " h\r", "Stack", "NORMAL")]
#[tokio::test(flavor = "multi_thread")]
async fn extend_mode_closes_when_the_focus_moves_to_another_pane_or_list(
    #[case] start: &str,
    #[case] keys: &str,
    #[case] focus: &str,
    #[case] modes: &str,
) {
    let repo = round_trips();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(120, 30);
    press(&mut app, start).await;
    assert_eq!(statusline_modes(&mut app), "EXTEND ‹ NORMAL", "{}", app.screen());

    press(&mut app, keys).await;

    assert_eq!(focused_title(&mut app).as_deref(), Some(focus), "{}", app.screen());
    assert_eq!(statusline_modes(&mut app), modes, "{}", app.screen());
}

#[tokio::test(flavor = "multi_thread")]
async fn going_back_to_a_commit_shows_it_from_its_description() {
    let repo = spaced_hunks();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(120, 30);
    press(&mut app, "ljlze\x1b").await;
    assert!(focus_path(&mut app).ends_with("hunk 15/15"), "{}", app.screen());

    app.keys("hhjk").await;

    let lines = app.screen().pane("Diff").rows;
    assert!(
        lines.iter().take(3).any(|line| line.contains("spaced hunks")),
        "{}",
        app.screen()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn j_to_a_hunk_near_the_bottom_shows_it_whole_with_a_margin() {
    let repo = spaced_hunks();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(120, 30);
    app.keys("ljl").await;

    for hunk in 1..8 {
        app.keys("j").await;
        // The hunk of the line that changed at `changed` runs from three lines above it to three below it, and the next
        // hunk's header and its first two lines are the margin below it.
        let changed = 20 * hunk + 10;
        let lines = app.screen().pane("Diff").rows;
        let shows = |text: String| lines.iter().any(|line| line.trim_end().ends_with(&text));
        assert!(
            shows(format!(" line {}", changed - 3)) && shows(format!(" line {}", changed + 3)),
            "hunk {}:\n{}",
            hunk + 1,
            app.screen()
        );
        assert!(
            shows(format!(" line {}", changed + 18)),
            "hunk {}:\n{}",
            hunk + 1,
            app.screen()
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_selects_the_node_that_its_pane_shows_under_it() {
    let repo = stack();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(200, 40);

    // `click_on` clicks the first place that shows the text, which is in the intended pane, because the panes after it
    // are to its right.
    app.click_on("first: add b").await;
    assert!(focus_path(&mut app).ends_with("lwrp"), "{}", app.screen());
    app.click_on("lib.rs").await;
    assert!(focus_path(&mut app).ends_with("› src/lib.rs"), "{}", app.screen());
    app.click_on("fn b() {}").await;
    assert!(focus_path(&mut app).ends_with("› hunk 1/1 › 2"), "{}", app.screen());
}

/// A click in the panes selects what it hits and gives it the keys, so it closes view mode, every list and extend mode,
/// whose keys would otherwise act on another range than the one that the panes then show.
#[rstest]
#[case::view_mode_over_a_list("suz")]
#[case::view_mode_over_extend_mode("vz")]
#[tokio::test(flavor = "multi_thread")]
async fn a_click_in_the_panes_closes_the_modes_over_the_tree(#[case] keys: &str) {
    let repo = stack();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(200, 40);
    press(&mut app, keys).await;

    // Only the stack pane shows the change ID before the title.
    app.click_on("lwrp first: add b").await;

    assert_eq!(statusline_modes(&mut app), "NORMAL", "{}", app.screen());
    assert!(focus_path(&mut app).ends_with("lwrp"), "{}", app.screen());
}

/// `l` from a description in the files pane selects its one hunk in the diff pane, which shows every line of the
/// description as selected, and `l` again selects the hunk's first line, as for the hunk of a file.
#[tokio::test(flavor = "multi_thread")]
async fn l_goes_from_a_description_to_its_hunk_and_then_to_its_lines() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(&[&trunk], "title\n\nbody\n", &[("a.rs", Some("fn a() {}\n"))]);
    repo.edit(&commit);
    let mut app = Harness::launch(repo.root()).await;
    let backgrounds = |app: &mut Harness| ["title", "body"].map(|text| row_background(app, "Diff", text));

    app.keys("ll").await;
    assert!(
        focus_path(&mut app).ends_with("› description › hunk 1/1"),
        "{}",
        app.screen()
    );
    assert_eq!(
        backgrounds(&mut app),
        [jujuba::SELECTION_BACKGROUND; 2],
        "{}",
        app.screen()
    );

    app.keys("l").await;
    assert!(
        focus_path(&mut app).ends_with("› description › hunk 1/1 › line 1"),
        "{}",
        app.screen()
    );
    assert_eq!(
        backgrounds(&mut app),
        [jujuba::SELECTION_BACKGROUND, Color::Reset],
        "{}",
        app.screen()
    );
}

/// The diff pane shows the entries that the files pane selects: one entry, a run of entries one after another, or,
/// after `%`, every entry of the commit.
#[tokio::test(flavor = "multi_thread")]
async fn the_diff_pane_shows_the_entries_that_the_files_pane_selects() {
    let repo = changed_lines();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 60);
    let shows = |app: &mut Harness, text: &str| app.screen().to_string().contains(text);

    // The file `a` alone.
    app.keys("lj").await;
    assert!(
        shows(&mut app, "+line 5 changed") && !shows_entry(&app.screen(), "f"),
        "{}",
        app.screen()
    );

    // The description and `a`, then every entry.
    app.keys("vk").await;
    assert!(
        shows(&mut app, "description") && shows(&mut app, "+line 5 changed"),
        "{}",
        app.screen()
    );
    assert!(!shows_entry(&app.screen(), "f"), "{}", app.screen());
    app.key(KeyCode::Esc).await;
    app.keys("%").await;
    assert!(
        shows(&mut app, "+line 5 changed") && shows_entry(&app.screen(), "f"),
        "{}",
        app.screen()
    );
}

/// Every pane keeps the position in view, the head of the selection's deepest part, whichever pane has the focus, so
/// moving the focus scrolls no pane: after reading a later file's diff, `h` leaves the files pane on that file.
#[tokio::test(flavor = "multi_thread")]
async fn h_after_reading_a_later_file_leaves_every_pane_where_it_was() {
    let repo = many_rust_files();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 12);
    // Every row of the files pane, then the diff pane from the description to the hunk of the seventh file.
    app.keys("l%l").await;
    app.keys("jjjjjjj").await;
    assert!(
        focus_path(&mut app).ends_with("› src/f06.rs › hunk 1/1"),
        "{}",
        app.screen()
    );
    let bodies = |app: &mut Harness| {
        let screen = app.screen();
        ["Stack", "Files", "Diff"].map(|name| screen.pane(name).rows)
    };
    let before = bodies(&mut app);

    app.keys("h").await;

    assert_eq!(focused_title(&mut app).as_deref(), Some("Files"), "{}", app.screen());
    assert_eq!(bodies(&mut app), before, "{}", app.screen());
    assert!(
        files_rows(&mut app).contains(&"0/1 f06.rs".to_owned()),
        "{}",
        app.screen()
    );
}

/// `z` opens view mode until `esc`, and its `pagedown` scrolls the pane with the focus, here the files pane, by a page
/// without moving the selection, even past it. The next key that moves the selection brings the pane back to it.
#[tokio::test(flavor = "multi_thread")]
async fn view_mode_scrolls_the_files_pane_freely_until_the_selection_moves() {
    let repo = many_rust_files();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 12);
    app.keys("ljj").await;
    assert!(
        files_rows(&mut app).contains(&"0/1 f00.rs".to_owned()),
        "{}",
        app.screen()
    );

    app.keys("z").await;
    let before = app.screen().pane("Files").rows;
    app.keys("J").await;
    let scrolled = app.screen().pane("Files").rows;
    assert_eq!(scrolled.first(), before.get(5), "{}", app.screen());
    app.keys("K").await;
    assert_eq!(app.screen().pane("Files").rows, before);
    app.key(KeyCode::PageDown).await;

    assert!(focus_path(&mut app).ends_with("› src/f00.rs"), "{}", app.screen());
    assert!(
        !files_rows(&mut app).contains(&"0/1 f00.rs".to_owned()),
        "{}",
        app.screen()
    );
    assert!(app.screen().contains("┌ View"), "{}", app.screen());

    app.key(KeyCode::Esc).await;
    app.keys("j").await;

    assert!(focus_path(&mut app).ends_with("› src/f01.rs"), "{}", app.screen());
    assert!(
        files_rows(&mut app).contains(&"0/1 f01.rs".to_owned()),
        "{}",
        app.screen()
    );
}

/// The row of the files pane that shows `path`, counted from the pane's top.
fn files_pane_row(app: &mut Harness, path: &str) -> Option<usize> {
    let name = path.rsplit('/').next().unwrap_or(path);

    app.screen()
        .pane("Files")
        .rows
        .iter()
        .position(|row| row.split_whitespace().last() == Some(name))
}

#[rstest]
#[case::stack("", "Stack", 4, "title-tail", Some("0/2"))]
#[case::files("l tj", "Files", 4, "tail.rs", Some("0/1"))]
#[case::list("su", "Unreviewed", 2, "path-tail.rs", None)]
#[tokio::test(flavor = "multi_thread")]
async fn horizontal_scrolling_reveals_the_rest_of_a_pane_row(
    #[case] keys: &str,
    #[case] pane: &str,
    #[case] steps: usize,
    #[case] tail: &str,
    #[case] count: Option<&str>,
) {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(
        &[&trunk],
        "review 12345678901234567890 title-tail",
        &[("folder/12345678901234567890-path-tail.rs", Some("fn a() {}\n"))],
    );
    repo.edit(&commit);
    let mut app = Harness::launch(repo.root()).await;
    app.keys(keys).await;
    let before = app.screen().pane(pane).rows;
    let path = focus_path(&mut app);
    assert!(before.iter().all(|row| !row.contains(tail)), "{}", app.screen());

    press(&mut app, &format!("z{}\x1b", "L".repeat(steps))).await;
    let screen = app.screen();
    let rows = screen.pane(pane).rows;
    assert!(
        rows.iter().zip(&before).any(|(after, before)| {
            let Some((fixed, text)) = after.split_once('┊') else {
                return false;
            };
            text.contains(tail)
                && before.split_once('┊').is_some_and(|(previous, _)| previous == fixed)
                && count.is_none_or(|count| fixed.trim() == count)
        }),
        "{screen}"
    );
    assert_eq!(focus_path(&mut app), path);

    press(&mut app, &format!("z{}\x1b", "H".repeat(steps))).await;
    assert_eq!(app.screen().pane(pane).rows, before);
}

#[tokio::test(flavor = "multi_thread")]
async fn changing_the_active_list_resets_its_horizontal_scroll() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(
        &[&trunk],
        "commit",
        &[("folder/12345678901234567890-path-tail.rs", Some("fn a() {}\n"))],
    );
    repo.edit(&commit);
    let mut app = Harness::launch(repo.root()).await;
    app.keys("su").await;
    let before = app.screen().pane("Unreviewed").rows;

    press(&mut app, "zLL\x1b").await;
    assert!(
        app.screen()
            .pane("Unreviewed")
            .rows
            .iter()
            .any(|row| row.contains("path-tail.rs")),
        "{}",
        app.screen()
    );

    // Switching to another list and leaving it back to Unreviewed resets the horizontal scroll.
    app.keys("sc").await;
    app.key(KeyCode::Esc).await;
    assert_eq!(app.screen().pane("Unreviewed").rows, before, "{}", app.screen());
}

/// The review counter column of the Stack and Files panes is at least 5 columns wide and sizes the Stack pane to its
/// largest commit rather than the stack's combined total.
#[tokio::test(flavor = "multi_thread")]
async fn stack_and_files_progress_gutters_keep_five_columns_up_to_two_digit_commits() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    repo.set_trunk(&trunk);
    // Six commits of 18 items each (description + 17 files) give a 3-digit stack total (108) with 2-digit commits,
    // plus one small commit with 2 items (1 digit).
    let mut parent = trunk;
    for commit_index in 0..6 {
        let names = (0..17)
            .map(|file| format!("c{commit_index}_f{file:02}.rs"))
            .collect_vec();
        let files = names.iter().map(|name| (name.as_str(), Some("fn x() {}\n"))).collect_vec();
        parent = repo.commit(&[&parent], &format!("big {commit_index}"), &files);
    }
    let small = repo.commit(&[&parent], "small", &[("only.rs", Some("fn only() {}\n"))]);
    repo.edit(&small);
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 30);

    let gutter_width = |app: &mut Harness, pane: &str| {
        app.screen()
            .pane(pane)
            .rows
            .first()
            .and_then(|row| row.split_once('┊'))
            .map(|(gutter, _)| gutter.chars().count())
    };
    assert_eq!(gutter_width(&mut app, "Stack"), Some(5), "{}", app.screen());
    assert_eq!(gutter_width(&mut app, "Files"), Some(5), "{}", app.screen());
    let diff_header = app.screen().pane("Diff").header;
    assert!(!diff_header.contains("description"), "{diff_header}");
    let small_desc = app.position_of("small").expect("small description shows");

    // Moving from the 1-digit commit to a 2-digit commit keeps the Files pane's separator and the description header's
    // review counter in the same column.
    app.keys("j").await;
    assert_eq!(gutter_width(&mut app, "Files"), Some(5), "{}", app.screen());
    let big_desc = app.position_of("big 5").expect("big description shows");
    assert_eq!(small_desc.x, big_desc.x, "{}", app.screen());
}

#[tokio::test(flavor = "multi_thread")]
async fn horizontal_scrolling_in_the_file_tree_uses_one_offset_for_every_depth() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(
        &[&trunk],
        "folders",
        &[
            ("Cargo.toml", Some("[package]\n")),
            ("src/a/x.rs", Some("fn x() {}\n")),
            ("src/a/very-long-filename-that-scrolls.rs", Some("fn y() {}\n")),
        ],
    );
    repo.edit(&commit);
    let mut app = Harness::launch(repo.root()).await;
    app.keys("l").await;
    let before = app.screen().pane("Files").rows;
    assert!(before.iter().any(|row| row.ends_with("┊     x.rs")), "{}", app.screen());

    press(&mut app, "zllll\x1b").await;

    let screen = app.screen();
    assert!(
        screen.pane("Files").rows.iter().any(|row| row.ends_with("┊ x.rs")),
        "{screen}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn horizontal_scrolling_stops_at_the_last_column() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(
        &[&trunk],
        "review 12345678901234567890 title-tail",
        &[("folder/12345678901234567890-path-tail.rs", Some("fn a() {}\n"))],
    );
    repo.edit(&commit);
    let mut app = Harness::launch(repo.root()).await;

    // Scrolling far right stops once the end of the longest row is at the right edge, and one `h` immediately scrolls
    // back left rather than unwinding overshoot.
    press(&mut app, "zLLLLLLLLLL\x1b").await;
    let at_end = app.screen().pane("Stack").rows;
    assert!(at_end.iter().any(|row| row.contains("title-tail")), "{}", app.screen());
    press(&mut app, "zL\x1b").await;
    assert_eq!(app.screen().pane("Stack").rows, at_end, "{}", app.screen());
    press(&mut app, "zh\x1b").await;
    assert_ne!(app.screen().pane("Stack").rows, at_end, "{}", app.screen());
}

/// `zd` scrolls the pane with the focus by half a page and moves the selection with it, so that the selection stays
/// on its screen row, on the file that shows there now, and where the pane can't scroll further, moves the selection
/// to the last file.
#[tokio::test(flavor = "multi_thread")]
async fn zd_moves_the_selection_with_the_half_page_that_it_scrolls() {
    let repo = many_rust_files();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 12);
    app.keys("ljj").await;
    let row = files_pane_row(&mut app, "src/f00.rs");
    assert!(row.is_some(), "{}", app.screen());

    app.keys("zd").await;

    let path = focus_path(&mut app);
    let file = path.rsplit(" › ").next().unwrap_or_default().to_owned();
    assert!(file != "src/f00.rs" && file.starts_with("src/f"), "{}", app.screen());
    assert_eq!(files_pane_row(&mut app, &file), row, "{}", app.screen());
    assert!(
        app.screen().contains("┌ View"),
        "view mode stays open:\n{}",
        app.screen()
    );

    // Where the pane can't scroll further, `d` still moves the selection, as far as the last file.
    app.keys("ddd").await;
    assert!(focus_path(&mut app).ends_with("› src/f11.rs"), "{}", app.screen());
}

#[tokio::test(flavor = "multi_thread")]
async fn j_steps_over_a_closed_folder() {
    let repo = folders();
    let mut app = Harness::launch(repo.root()).await;
    app.keys("ljjj").await;
    app.key(KeyCode::Backspace).await;

    app.keys("j").await;

    assert!(focus_path(&mut app).ends_with("› src/b.rs"), "{}", app.screen());
    assert_eq!(
        files_rows(&mut app),
        [
            "0/1 description",
            "0/1 Cargo.toml",
            "0/3 ▾ src/",
            "0/2 ▸ a/",
            "0/1 b.rs"
        ],
        "{}",
        app.screen()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn backspace_closes_and_selects_the_folder_of_a_file_only_in_the_files_pane() {
    let repo = folders();
    let mut app = Harness::launch(repo.root()).await;

    // From `x.rs` in the files pane, Backspace closes `a/` and selects it.
    app.keys("ljjjj").await;
    app.key(KeyCode::Backspace).await;
    assert!(focus_path(&mut app).ends_with("› src/a/"), "{}", app.screen());
    assert!(
        files_rows(&mut app).contains(&"0/2 ▸ a/".to_owned()),
        "{}",
        app.screen()
    );

    // In the diff pane, on the hunk of `b.rs`, it does nothing.
    app.keys("jl").await;
    let path = focus_path(&mut app);
    app.key(KeyCode::Backspace).await;
    assert_eq!(focus_path(&mut app), path, "{}", app.screen());
    assert!(
        files_rows(&mut app).contains(&"0/3 ▾ src/".to_owned()),
        "{}",
        app.screen()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_selection_that_lands_inside_a_closed_folder_opens_it() {
    let repo = folders();
    let mut app = Harness::launch(repo.root()).await;
    app.keys("ljj").await;
    app.key(KeyCode::Backspace).await;
    assert!(
        files_rows(&mut app).contains(&"0/3 ▸ src/".to_owned()),
        "{}",
        app.screen()
    );

    // The unreviewed list's items are the description and the hunks of `Cargo.toml` and `x.rs`.
    app.keys("sujj").await;

    assert!(
        focus_path(&mut app).ends_with("› src/a/x.rs › hunk 1/1"),
        "{}",
        app.screen()
    );
    let rows = files_rows(&mut app);
    assert!(
        rows.contains(&"0/3 ▾ src/".to_owned()) && rows.contains(&"0/2 ▾ a/".to_owned()),
        "{}",
        app.screen()
    );
}

/// The key `esc` in the keys of [`press`].
const ESC: &str = "\x1b";
