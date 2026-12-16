use std::assert_matches;

use itertools::Itertools as _;
use jujuba_diff::RowKind;
use jujuba_keymap::{Mode, Overlay};
use jujuba_model::{LineNumber, RepoPath, Side};
use jujuba_repo_fixture::TestRepo;
use jujuba_review::Progress;
use ratatui::style::Style;
use rstest::rstest;

use super::{TestApp, split_keys, support::*};
use crate::{
    Focused, Info, Notice, Pane,
    commits::CommitModel,
    content::{HunkLineCounts, ShapeBody},
    models::{PathStep, SelectionModel},
    view::panes::{DiffItem, FilesLine, PaneModel, RowSides, Shown, SideLine},
};

#[tokio::test(flavor = "multi_thread")]
async fn opening_a_repository_shows_its_stack() {
    let repo = stack();

    let app = TestApp::launch(repo.root()).await;

    let titles = app.state().commits().iter().map(CommitModel::title).collect_vec();
    assert_eq!(titles, ["second: add c", "first: add b"]);

    // The diff pane shows the oldest commit, where the review starts: its description, then its file with its hunk.
    assert!(app.diff_shows_file("src/lib.rs"));
    let shape = app
        .shown_file("src/lib.rs")
        .expect("src/lib.rs is listed")
        .diff
        .shape()
        .expect("src/lib.rs is diffed");
    let ShapeBody::Text(text) = &shape.body else {
        panic!("expected text diff for src/lib.rs");
    };
    assert_matches!(
        text.hunks.as_slice(),
        [hunk]
            if hunk.old_start == LineNumber::new(1)
                && hunk.new_start == LineNumber::new(1)
                && matches!(
                    hunk.line_counts,
                    HunkLineCounts {
                        context: 1,
                        removed: 0,
                        added: 1,
                    }
                )
    );
    assert!(app.diff_rows().iter().any(|line| {
        matches!(line.kind, RowKind::Added { new } if new == LineNumber::new(2)) && line.text == "fn b() {}"
    }));
}

#[tokio::test(flavor = "multi_thread")]
async fn movements_walk_the_review_tree() {
    let repo = stack();
    let first = repo.find("first: add b").change_id();
    let second = repo.find("second: add c").change_id();
    let mut app = TestApp::launch(repo.root()).await;
    // `k` goes up from the oldest commit, where the start is, to the newest one. `l` enters its description, `j` goes
    // to its file, `l` to the file's hunk.
    app.keys(["kljl"]).await;
    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("src/c.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );

    // `j` on the last hunk of the selected file wraps around to the first, and says so.
    app.keys(["j"]).await;
    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("src/c.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );
    assert_matches!(app.notice(), Some(Notice::Info(Info::Wrapped("diff"))));

    // `h` goes back to the folder `src/` in the files pane, the first `j` to `c.rs`, its last entry, and the second
    // around to the first.
    app.keys(["hjj"]).await;
    assert_matches!(app.notice(), Some(Notice::Info(Info::Wrapped("files"))));

    // At the commit level, `j` goes to the older commit, and from the last commit around to the first.
    app.keys(["hj"]).await;
    assert_eq!(app.selection().head.commit(), Some(&first));
    // From the last commit, `j` goes around to the newest commit.
    app.keys(["j"]).await;
    assert_eq!(app.selection().head.commit(), Some(&second));
    assert_matches!(app.notice(), Some(Notice::Info(Info::Wrapped("stack"))));
}

/// An action followed by its opposite comes back to the exact screen and state from before it, from every pane and
/// level, in extend mode, in a list, and on one commit or several. Each pair is the keys of an action and of its
/// opposite, after keys that lead to the state where the pair starts, if any. The test skips a pair when a key of its
/// action changes nothing, such as `h` in the stack pane or in a list, or a boundary no-op such as `backspace` outside
/// a folder. In extend mode, an action that moves the focus to another pane or list closes extend mode, so `v` after
/// its opposite opens extend mode again, on the range that stayed selected. The fixture fits in every pane, so no key
/// scrolls one.
#[rstest]
#[case::stack_pane("j", StartingState::Normal)]
#[case::stack_pane_several_commits("%", StartingState::Range)]
#[case::stack_pane_extending("vj", StartingState::Extend)]
#[case::files_pane_description("jl", StartingState::Normal)]
#[case::files_pane_folder("jlj", StartingState::Normal)]
#[case::files_pane_closed_folder("jlj<bs>", StartingState::Normal)]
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
#[case::unreviewed_list_on_its_first_item("sr", StartingState::List)]
#[case::unreviewed_list("jljjlsrj", StartingState::List)]
// The comments list starts after the unreviewed list was open once, which keeps the key of its item in its place.
#[case::comments_list("jljjllccNote<enter>sr<esc>sc", StartingState::List)]
#[case::version("j[", StartingState::Version)]
#[case::interdiff_pane("j[ljl", StartingState::Normal)]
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
        ("", "s", "<esc>"),
        ("", "z", "<esc>"),
        ("", "/", "<esc>"),
        ("", "/b", "<esc>"),
        ("", "?", "<esc>"),
        ("", "cc", "<esc>"),
        ("", "ce", "<esc>"),
        ("", " ", "<esc>"),
        ("", " b", "<esc>"),
        ("", " h", "<esc>"),
        ("", " B", "<esc>"),
        ("", " w", "<esc>"),
        ("", " t", " t"),
        ("", " v", " v v"),
        ("", "r", "u"),
        ("r", "u", "U"),
        ("ru", "U", "u"),
        ("", "cd", "u"),
        ("cd", "u", "U"),
        ("", "cy", "u"),
        ("cy", "u", "U"),
    ];
    // `j` and `k` from several nodes outside extend mode move from the head and drop the rest, and from a version at
    // the commit level, they move to another commit and drop the version, which no key brings back.
    let moves = moves
        .into_iter()
        .filter(|_| !matches!(state, StartingState::Range | StartingState::Version))
        .map(|(action, opposite)| ("", action, opposite));
    // In a list, the opposite of `esc` is the key that opens the same list again, which differs between the starting
    // states, so the tests of the lists check it. Outside extend mode and lists, `esc` changes nothing.
    let escape = [("", "<esc>", "v")]
        .into_iter()
        .filter(|_| matches!(state, StartingState::Extend));
    // Opening a list over another open list and pressing `esc` returns to the outer list, on the item that it was on.
    let nested_lists = [("", "sr", "<esc>"), ("", "sc", "<esc>"), ("", "s/", "<esc>")]
        .into_iter()
        .filter(|_| matches!(state, StartingState::List));
    // `enter` in a list goes to its items rather than opening a folder.
    let folders = [("", "<enter>", "<bs>")]
        .into_iter()
        .filter(|_| !matches!(state, StartingState::List));

    let repo = round_trips();
    let launch = async || {
        let mut app = TestApp::launch(repo.root()).await;
        app.resize(120, 60);

        app.keys(split_keys(start)).await;

        app
    };
    let mut app = launch().await;
    let mut failures = Vec::new();
    for (setup, action, opposite) in moves.chain(escape).chain(nested_lists).chain(folders).chain(pairs) {
        let start = match setup.is_empty() {
            true => None,
            false => Some(RoundTrip::of(&mut app).await),
        };

        app.keys([setup]).await;
        let before = RoundTrip::of(&mut app).await;
        // A setup that changes nothing, such as a key that doesn't apply where the focus is, leaves no state for the
        // pair to start from.
        if start.is_some_and(|start| start == before) {
            continue;
        }

        let extending = app.selection().is_extending;
        let focus = app.selection().focused;
        let mut changes = true;
        let mut last = RoundTrip::of(&mut app).await;
        for key in split_keys(action) {
            app.keys([key]).await;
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

        let modes = app.state().open_modes().collect_vec();
        let closed_extend = extending
            && modes.first() == Some(&Mode::Tree)
            && !app.selection().is_extending
            && !matches!(modes.last(), Some(Mode::Overlay(Overlay::Input(_))))
            && app.selection().focused != focus;
        app.keys([opposite]).await;

        if closed_extend {
            app.keys(["v"]).await;
        }

        let after = RoundTrip::of(&mut app).await;

        if after != before {
            failures.push(format!(
                "{action:?} then {opposite:?}{}:\n{}",
                if (&after.selection, &after.modes) == (&before.selection, &before.modes) {
                    ""
                } else {
                    ", and the selection or the modes differ"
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

/// What an action and its opposite must leave as it was: the screen, with the style of each cell, the selection, with
/// its parts below the level that the panes show, and the open modes.
#[derive(PartialEq, Eq)]
struct RoundTrip {
    /// The cells of the screen, by row.
    rows: Vec<Vec<(String, Style)>>,

    selection: SelectionModel,
    modes: Vec<Mode>,
}

impl RoundTrip {
    /// The screen, the selection and the modes, once the timers ran out, because a notice that shows for a while is a
    /// message rather than state.
    async fn of(app: &mut TestApp) -> Self {
        // `settle` skips only the timers that the app waits for, which a notice's timer isn't. The loop ends because
        // each timer fires once.
        while let Some(event) = app.session.skip_to_next_timer() {
            app.handle(event);
            app.settle().await;
        }

        Self {
            rows: app.cells(),
            selection: app.selection(),
            modes: app.state().open_modes().collect_vec(),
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

/// Extending locks the anchor of the focused pane or list, so moving focus to another scope, running a verb on the
/// selection, or replacing the shown document unlocks it while keeping the range selected. Moving between levels inside
/// the diff pane, opening helper overlays (`z`, `?`, `space`), or cancelling a comment editor keeps extending active.
/// An undo returns to the extending state of where the user acted.
#[rstest]
#[case::files_pane_to_stack_pane("jljjvj", "h", Focused::Pane(Pane::Stack), false)]
#[case::back_to_the_files_pane("jljjvj", "hl", Focused::Pane(Pane::Files), false)]
#[case::diff_pane_lines_to_hunks("jljjllvj", "h", Focused::Pane(Pane::Diff), true)]
#[case::stack_pane_to_a_list_and_its_item_s_pane("vj", "sr<esc>", Focused::Pane(Pane::Diff), false)]
#[case::reopen_same_list("srvj", "sr", Focused::Pane(Pane::List), false)]
#[case::undo_in_another_pane("jljjvjrhvj", "u", Focused::Pane(Pane::Files), true)]
#[case::pick("v", " h<enter>", Focused::Pane(Pane::Stack), false)]
#[case::save_comment("jljjllvj", "ccNote<enter>", Focused::Pane(Pane::Diff), false)]
#[case::undo_saved_comment("jljjllvj", "ccNote<enter>u", Focused::Pane(Pane::Diff), true)]
#[case::cancel_comment_editor("jljjllvj", "ccNote<esc>", Focused::Pane(Pane::Diff), true)]
#[case::blank_comment_enter("jljjllvj", "cc<enter>", Focused::Pane(Pane::Diff), true)]
#[case::yank_comments_of_selection("jljjllccNote<enter>vj", "cy", Focused::Pane(Pane::Diff), false)]
#[case::delete_nearest_comment("jljjllccNote<enter>vj", "cd", Focused::Pane(Pane::Diff), false)]
#[case::yank_in_comments_list("jljjllccNote<enter>scv", "cy", Focused::Pane(Pane::List), false)]
#[case::delete_in_comments_list("jljjllccNote<enter>scv", "cd", Focused::Pane(Pane::List), false)]
#[case::open_in_editor("jljjlvj", "o", Focused::Pane(Pane::Diff), false)]
#[case::select_level("jljjllvj", "%", Focused::Pane(Pane::Diff), false)]
#[case::close_folder("jljjv", "<bs>", Focused::Pane(Pane::Files), false)]
#[case::older_version("jv", "[", Focused::Pane(Pane::Stack), false)]
#[case::view_mode_extends("jljjllv", "ze<esc>", Focused::Pane(Pane::Diff), true)]
#[case::settings_tweak("jljjllvj", " d", Focused::Pane(Pane::Diff), true)]
#[tokio::test(flavor = "multi_thread")]
async fn extending_ends_on_scope_changes_and_verbs_and_stays_across_helpers(
    #[case] start: &str,
    #[case] keys: &str,
    #[case] focus: Focused,
    #[case] extending: bool,
) {
    let repo = round_trips();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys([start]).await;
    assert!(app.selection().is_extending);

    app.keys([keys]).await;

    assert_eq!(app.selection().focused, focus);
    assert_eq!(app.selection().is_extending, extending);
}

/// Saving a comment while extending ends extending and keeps the range selected, so a follow-up verb acts on the same
/// range while `j` moves on normally.
#[tokio::test(flavor = "multi_thread")]
async fn saving_a_comment_ends_extending_and_keeps_the_selected_range() {
    let repo = round_trips();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["jljjllvj"]).await;
    let selected_before = (app.selection().anchor, app.selection().head);
    assert_ne!(selected_before.0, selected_before.1);

    app.keys(["ccCheck these lines<enter>"]).await;

    let selection = app.selection();
    assert!(!selection.is_extending);
    assert_eq!((selection.anchor, selection.head), selected_before);
}

/// While extending, the focused pane's border takes the extend colour and the statusline shows `EXTEND` in place of
/// `NORMAL` (or above the open list), snapping back once extending ends.
#[tokio::test(flavor = "multi_thread")]
async fn extending_highlights_the_focused_pane_border_and_statusline() {
    use crate::view::{EXTEND_BORDER_COLOR, FOCUS_BORDER_COLOR};

    let repo = round_trips();
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(120, 30);

    let border_fg =
        |app: &TestApp, area: ratatui::layout::Rect| app.session.terminal().backend().buffer()[(area.x, area.y)].fg;
    let statusline = |app: &mut TestApp| app.screen().to_string().lines().last().unwrap_or_default().to_owned();

    let stack_area = app.stack_pane().frame().area;
    assert_eq!(border_fg(&app, stack_area), FOCUS_BORDER_COLOR);
    assert!(statusline(&mut app).ends_with(" NORMAL"));

    // Extending in the tree replaces `NORMAL` with `EXTEND` and colours the focused pane's border.
    app.keys(["v"]).await;
    assert_eq!(border_fg(&app, stack_area), EXTEND_BORDER_COLOR);
    assert!(statusline(&mut app).ends_with(" EXTEND"));
    assert!(!statusline(&mut app).contains("NORMAL"));

    // View mode sits over `EXTEND` without bringing back `NORMAL`.
    app.keys(["z"]).await;
    assert!(statusline(&mut app).ends_with(" VIEW  ‹  EXTEND"));

    // Leaving view mode and switching panes restores the normal focus border and `NORMAL`.
    app.keys(["<esc>", "l"]).await;
    let files_area = app.files_pane().frame().area;
    assert_eq!(border_fg(&app, files_area), FOCUS_BORDER_COLOR);
    assert!(statusline(&mut app).ends_with(" NORMAL"));

    // Extending in a list colours the list panel's border and places `EXTEND` over the list badge.
    app.keys(["sr", "v"]).await;
    let list_area = app.state().panes().area(Pane::List);
    assert_eq!(border_fg(&app, list_area), EXTEND_BORDER_COLOR);
    assert!(statusline(&mut app).ends_with(" EXTEND  ‹  UNREVIEWED  ‹  NORMAL"));
}

#[tokio::test(flavor = "multi_thread")]
async fn going_back_to_a_commit_shows_it_from_its_description() {
    let repo = spaced_hunks();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["kljlze<esc>"]).await;
    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("f")),
            PathStep::Hunk { index: 14, count: 15 },
        ]
    );

    app.keys(["hhjk"]).await;

    assert!(app.diff_pane().visible().take(3).any(|(_, line)| {
        matches!(
            line.item,
            DiffItem::DescriptionLine {
                text: "spaced hunks",
                ..
            }
        )
    }));
}

#[tokio::test(flavor = "multi_thread")]
async fn j_to_a_hunk_near_the_bottom_shows_it_whole_with_a_margin() {
    let repo = spaced_hunks();
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(120, 30);
    app.keys(["kljl"]).await;

    for hunk in 1..8 {
        app.keys(["j"]).await;
        // The hunk of the line that changed at `changed` runs from three lines above it to three below it, and the next
        // hunk's header and its first two lines are the margin below it.
        let changed = 20 * hunk + 10;
        let visible = app
            .diff_pane()
            .visible()
            .filter_map(|(_, line)| match line.item {
                DiffItem::Rows { sides, .. } => match sides {
                    RowSides::Inline(side) => match side.line {
                        SideLine::Text(text) => Some(text.text),
                        _ => None,
                    },
                    RowSides::Split { new, .. } => match new.line {
                        SideLine::Text(text) => Some(text.text),
                        _ => None,
                    },
                },
                _ => None,
            })
            .collect_vec();
        let shows = |text: String| visible.contains(&text.as_str());
        assert!(
            shows(format!("line {}", changed - 3)) && shows(format!("line {}", changed + 3)),
            "hunk {}: {visible:?}",
            hunk + 1
        );
        assert!(
            shows(format!("line {}", changed + 18)),
            "hunk {}: {visible:?}",
            hunk + 1
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_selects_the_node_that_its_pane_shows_under_it() {
    let repo = stack();
    let first = repo.find("first: add b").change_id();
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(200, 40);

    // `click_on` clicks the first place that shows the text, which is in the intended pane, because the panes after it
    // are to its right.
    app.click_on("first: add b").await;
    assert_eq!(app.selection().head.commit(), Some(&first));
    assert_eq!(app.selection().head.after_commit(), []);
    app.click_on("lib.rs").await;
    assert_eq!(
        app.selection().head.after_commit(),
        [PathStep::File(RepoPath::new("src/lib.rs"))]
    );
    app.click_on("fn b() {}").await;
    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("src/lib.rs")),
            PathStep::Hunk { index: 0, count: 1 },
            PathStep::Line {
                side: Side::New,
                number: LineNumber::new(2),
            },
        ]
    );
}

/// A click in the panes selects what it hits and gives it the keys, so it closes view mode, every list and extend mode,
/// whose keys would otherwise act on another range than the one that the panes then show.
#[rstest]
#[case::view_mode_over_a_list("srz")]
#[case::view_mode_over_extend_mode("vz")]
#[tokio::test(flavor = "multi_thread")]
async fn a_click_in_the_panes_closes_the_modes_over_the_tree(#[case] keys: &str) {
    let repo = stack();
    let first = repo.find("first: add b").change_id();
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(200, 40);
    app.keys([keys]).await;

    // Only the stack pane shows the change ID before the title.
    app.click_on("lwrp first: add b").await;

    assert_eq!(app.state().open_modes().collect_vec(), [Mode::Tree]);
    assert!(!app.selection().is_extending);
    assert_eq!(app.selection().head.commit(), Some(&first));
    assert_eq!(app.selection().head.after_commit(), []);
}

/// `l` from a description in the files pane selects its one hunk in the diff pane, which shows every line of the
/// description as selected, and `l` again selects the hunk's first line, as for the hunk of a file.
#[tokio::test(flavor = "multi_thread")]
async fn l_goes_from_a_description_to_its_hunk_and_then_to_its_lines() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(&[&trunk], "title\n\nbody\n", &[("a.rs", Some("fn a() {}\n"))]);
    repo.edit(&commit);
    let mut app = TestApp::launch(repo.root()).await;
    fn selected_desc_lines(app: &TestApp) -> Vec<(&str, bool)> {
        app.diff_pane()
            .visible()
            .filter_map(|(_, line)| match line.item {
                DiffItem::DescriptionLine { text, is_selected, .. } if ["title", "body"].contains(&text) => {
                    Some((text, is_selected))
                }
                _ => None,
            })
            .collect_vec()
    }

    app.keys(["ll"]).await;
    assert_eq!(
        app.selection().head.after_commit(),
        [PathStep::Description, PathStep::Hunk { index: 0, count: 1 }]
    );
    assert_eq!(selected_desc_lines(&app), [("title", true), ("body", true)]);

    app.keys(["l"]).await;
    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::Description,
            PathStep::Hunk { index: 0, count: 1 },
            PathStep::Line {
                side: Side::New,
                number: LineNumber::new(1),
            },
        ]
    );
    assert_eq!(selected_desc_lines(&app), [("title", true), ("body", false)]);
}

/// The diff pane shows the entries that the files pane selects: one entry, a run of entries one after another, or,
/// after `%`, every entry of the commit.
#[tokio::test(flavor = "multi_thread")]
async fn the_diff_pane_shows_the_entries_that_the_files_pane_selects() {
    let repo = changed_lines();
    let mut app = TestApp::launch(repo.root()).await;
    let visible_has_line_5 = |app: &TestApp| {
        app.diff_pane().visible().any(|(_, line)| match line.item {
            DiffItem::Rows {
                sides: RowSides::Inline(side),
                ..
            } => matches!(
                side.line,
                SideLine::Text(ref text) if matches!(text.kind, RowKind::Added { .. }) && text.text == "line 5 changed"
            ),
            DiffItem::Rows {
                sides: RowSides::Split { new, .. },
                ..
            } => matches!(
                new.line,
                SideLine::Text(ref text) if matches!(text.kind, RowKind::Added { .. }) && text.text == "line 5 changed"
            ),
            _ => false,
        })
    };
    // The file `a` alone.
    app.keys(["lj"]).await;
    assert!(visible_has_line_5(&app) && !app.diff_shows_file("f"));

    // The description and `a`, then every entry.
    app.keys(["vk"]).await;
    let two_entries_len = app.diff_pane().len();
    assert!(app.diff_shows_description() && visible_has_line_5(&app));
    assert!(!app.diff_shows_file("f"));
    app.keys(["<esc>%"]).await;
    assert!(app.diff_pane().len() > two_entries_len);
    assert!(
        app.diff_rows()
            .iter()
            .any(|line| matches!(line.kind, RowKind::Added { .. }) && line.text == "line 5 changed")
            && app.diff_shows_file("f")
    );
}

/// Every pane keeps the position in view, the head of the selection's deepest part, whichever pane has the focus, so
/// moving the focus scrolls no pane: after reading a later file's diff, `h` leaves the files pane on that file.
#[tokio::test(flavor = "multi_thread")]
async fn h_after_reading_a_later_file_leaves_every_pane_where_it_was() {
    let repo = many_rust_files();
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(160, 12);
    // Every row of the files pane, then the diff pane from the description to the hunk of the seventh file.
    app.keys(["l%ljjjjjjj"]).await;
    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("src/f06.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );
    let scrolls = |app: &TestApp| {
        (
            app.stack_pane().frame().first,
            app.files_pane().frame().first,
            app.diff_pane().frame().first,
        )
    };
    let before = scrolls(&app);

    app.keys(["h"]).await;

    assert_eq!(app.selection().focused, Focused::Pane(Pane::Files));
    assert_eq!(scrolls(&app), before);
    assert!(
        app.files_pane()
            .visible()
            .any(|(_, line)| { matches!(line, FilesLine::File { path, .. } if path.as_ref() == "src/f06.rs") })
    );
}

/// `z` opens view mode until `esc`, and its `pagedown` scrolls the pane with the focus, here the files pane, by a page
/// without moving the selection, even past it. The next key that moves the selection brings the pane back to it.
#[tokio::test(flavor = "multi_thread")]
async fn view_mode_scrolls_the_files_pane_freely_until_the_selection_moves() {
    let repo = many_rust_files();
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(160, 12);
    app.keys(["ljj"]).await;
    let shows_file = |app: &TestApp, expected: &str| {
        app.files_pane()
            .visible()
            .any(|(_, line)| matches!(line, FilesLine::File { path, .. } if path.as_ref() == expected))
    };
    assert!(shows_file(&app, "src/f00.rs"));

    app.keys(["z"]).await;
    let before = app.files_pane().frame().first;
    app.keys(["J"]).await;
    assert_eq!(app.files_pane().frame().first, before + 5);
    app.keys(["K"]).await;
    assert_eq!(app.files_pane().frame().first, before);
    app.keys(["<pagedown>"]).await;

    assert_eq!(
        app.selection().head.after_commit(),
        [PathStep::File(RepoPath::new("src/f00.rs"))]
    );
    assert!(!shows_file(&app, "src/f00.rs"));
    assert!(
        app.state()
            .open_modes()
            .any(|mode| mode == Mode::Overlay(Overlay::View))
    );

    app.keys(["<esc>j"]).await;

    assert_eq!(
        app.selection().head.after_commit(),
        [PathStep::File(RepoPath::new("src/f01.rs"))]
    );
    assert!(shows_file(&app, "src/f01.rs"));
}

/// The row of the files pane that shows `path`, counted from the pane's top.
fn files_pane_row(app: &TestApp, expected: &str) -> Option<u16> {
    app.files_pane().visible().find_map(|(y, line)| match line {
        FilesLine::File { path, .. } if path.as_ref() == expected => Some(y),
        _ => None,
    })
}

#[rstest]
#[case::stack("", "Stack", 4, "title-tail", Some("0/2"))]
#[case::files("l tj", "Files", 4, "tail.rs", Some("0/1"))]
#[case::list("sr", "Unreviewed", 2, "path-tail.rs", None)]
#[tokio::test(flavor = "multi_thread")]
async fn horizontal_scrolling_reveals_the_rest_of_a_pane_row(
    #[case] keys: &str,
    #[case] pane: &str,
    #[case] steps: usize,
    #[case] tail: &str,
    #[case] count: Option<&str>,
) {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(
        &[&trunk],
        "review 12345678901234567890 title-tail",
        &[("folder/12345678901234567890-path-tail.rs", Some("fn a() {}\n"))],
    );
    repo.edit(&commit);
    let mut app = TestApp::launch(repo.root()).await;
    app.keys([keys]).await;
    let before = app.screen().pane(pane).rows;
    let selection = app.selection();
    assert!(before.iter().all(|row| !row.contains(tail)), "{}", app.screen());

    app.keys([&format!("z{}<esc>", "L".repeat(steps))]).await;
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
    assert_eq!(app.selection(), selection);

    app.keys([&format!("z{}<esc>", "H".repeat(steps))]).await;
    assert_eq!(app.screen().pane(pane).rows, before);
}

#[tokio::test(flavor = "multi_thread")]
async fn changing_the_active_list_resets_its_horizontal_scroll() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(
        &[&trunk],
        "commit",
        &[("folder/12345678901234567890-path-tail.rs", Some("fn a() {}\n"))],
    );
    repo.edit(&commit);
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["sr"]).await;
    let before = app.screen().pane("Unreviewed").rows;

    app.keys(["zLL<esc>"]).await;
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
    app.keys(["sc<esc>"]).await;
    assert_eq!(app.screen().pane("Unreviewed").rows, before, "{}", app.screen());
}

/// The review counter column of the Stack and Files panes is at least 5 columns wide and sizes the Stack pane to its
/// largest commit rather than the stack's combined total.
#[tokio::test(flavor = "multi_thread")]
async fn stack_and_files_progress_gutters_keep_five_columns_up_to_two_digit_commits() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[]);
    repo.set_trunk(&trunk);
    // Six commits of 18 items each (description + 17 files) give a 3-digit stack total (108) with 2-digit commits,
    // plus one small commit with 2 items (1 digit).
    let mut parent = trunk;
    for commit_index in 0..6 {
        let names = (0..17)
            .map(|file| format!("c{commit_index}_f{file:02}.rs"))
            .collect_vec();
        let files = names
            .iter()
            .map(|name| (name.as_str(), Some("fn x() {}\n")))
            .collect_vec();
        parent = repo.commit(&[&parent], &format!("big {commit_index}"), &files);
    }

    let small = repo.commit(&[&parent], "small", &[("only.rs", Some("fn only() {}\n"))]);
    repo.edit(&small);
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(160, 30);

    assert_eq!(app.stack_pane().frame().gutter_width, 5);
    assert_eq!(app.files_pane().frame().gutter_width, 5);
    assert_ne!(app.diff_pane().header().shown, Shown::Description);
    let small_desc = app.position_of("small").expect("small description shows");

    // Moving from the 1-digit commit to a 2-digit commit keeps the Files pane's separator and the description header's
    // review counter in the same column.
    app.keys(["j"]).await;
    assert_eq!(app.files_pane().frame().gutter_width, 5);
    let big_desc = app.position_of("big 5").expect("big description shows");
    assert_eq!(small_desc.x, big_desc.x, "{}", app.screen());
}

#[tokio::test(flavor = "multi_thread")]
async fn horizontal_scrolling_in_the_file_tree_uses_one_offset_for_every_depth() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[]);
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
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["l"]).await;
    let before = app.screen().pane("Files").rows;
    assert!(before.iter().any(|row| row.ends_with("┊     x.rs")), "{}", app.screen());

    app.keys(["zllll<esc>"]).await;

    let screen = app.screen();
    assert!(
        screen.pane("Files").rows.iter().any(|row| row.ends_with("┊ x.rs")),
        "{screen}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn horizontal_scrolling_stops_at_the_last_column() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(
        &[&trunk],
        "review 12345678901234567890 title-tail",
        &[("folder/12345678901234567890-path-tail.rs", Some("fn a() {}\n"))],
    );
    repo.edit(&commit);
    let mut app = TestApp::launch(repo.root()).await;

    // Scrolling far right stops once the end of the longest row is at the right edge, and one `h` immediately scrolls
    // back left rather than unwinding overshoot.
    app.keys(["zLLLLLLLLLL<esc>"]).await;
    let at_end = app.screen().pane("Stack").rows;
    assert!(at_end.iter().any(|row| row.contains("title-tail")), "{}", app.screen());
    app.keys(["zL<esc>"]).await;
    assert_eq!(app.screen().pane("Stack").rows, at_end, "{}", app.screen());
    app.keys(["zh<esc>"]).await;
    assert_ne!(app.screen().pane("Stack").rows, at_end, "{}", app.screen());
}

/// `zd` scrolls the pane with the focus by half a page and moves the selection with it, so that the selection stays
/// on its screen row, on the file that shows there now, and where the pane can't scroll further, moves the selection
/// to the last file.
#[tokio::test(flavor = "multi_thread")]
async fn zd_moves_the_selection_with_the_half_page_that_it_scrolls() {
    let repo = many_rust_files();
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(160, 12);
    app.keys(["ljj"]).await;
    let row = files_pane_row(&app, "src/f00.rs");
    assert!(row.is_some());

    app.keys(["zd"]).await;

    let selected = match app.selection().head.after_commit() {
        [PathStep::File(path)] => path.clone(),
        other => panic!("expected a file selection, got {other:?}"),
    };
    assert!(selected.as_ref() != "src/f00.rs" && selected.as_ref().starts_with("src/f"));
    assert_eq!(files_pane_row(&app, selected.as_ref()), row);
    assert!(
        app.state()
            .open_modes()
            .any(|mode| mode == Mode::Overlay(Overlay::View))
    );

    // Where the pane can't scroll further, `d` still moves the selection, as far as the last file.
    app.keys(["ddd"]).await;
    assert_eq!(
        app.selection().head.after_commit(),
        [PathStep::File(RepoPath::new("src/f11.rs"))]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn j_steps_over_a_closed_folder() {
    let repo = folders();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["ljjj<bs>j"]).await;

    assert_eq!(
        app.selection().head.after_commit(),
        [PathStep::File(RepoPath::new("src/b.rs"))]
    );
    let rows = app
        .files_pane()
        .visible()
        .filter_map(|(_, line)| match line {
            FilesLine::Description { row } => Some(("description", false, row.progress)),
            FilesLine::File { path, row, .. } => Some((path.as_ref(), false, row.progress)),
            FilesLine::Folder {
                path, is_closed, row, ..
            } => Some((path.as_ref(), is_closed, row.progress)),
            FilesLine::Separator | FilesLine::Comment { .. } => None,
        })
        .collect_vec();
    assert_eq!(
        rows,
        [
            ("description", false, Some(Progress::known(0, 1))),
            ("Cargo.toml", false, Some(Progress::known(0, 1))),
            ("src", false, Some(Progress::known(0, 3))),
            ("src/a", true, Some(Progress::known(0, 2))),
            ("src/b.rs", false, Some(Progress::known(0, 1))),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn backspace_closes_and_selects_the_folder_of_a_file_only_in_the_files_pane() {
    let repo = folders();
    let mut app = TestApp::launch(repo.root()).await;
    let folder_closed =
        |app: &TestApp, expected: &str| app.state().view_options().folds.is_closed(&RepoPath::new(expected));

    // From `x.rs` in the files pane, Backspace closes `a/` and selects it.
    app.keys(["ljjjj<bs>"]).await;
    assert_eq!(
        app.selection().head.after_commit(),
        [PathStep::Folder(RepoPath::new("src/a"))]
    );
    assert!(folder_closed(&app, "src/a"));

    // In the diff pane, on the hunk of `b.rs`, it does nothing.
    app.keys(["jl"]).await;
    let before = app.selection();
    app.keys(["<bs>"]).await;
    assert_eq!(app.selection(), before);
    assert!(!folder_closed(&app, "src"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_selection_that_lands_inside_a_closed_folder_opens_it() {
    let repo = folders();
    let mut app = TestApp::launch(repo.root()).await;
    let folder_closed =
        |app: &TestApp, expected: &str| app.state().view_options().folds.is_closed(&RepoPath::new(expected));
    app.keys(["ljj<bs>"]).await;
    assert!(folder_closed(&app, "src"));

    // The unreviewed list's items are the description and the hunks of `Cargo.toml` and `x.rs`.
    app.keys(["srjj"]).await;

    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("src/a/x.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );
    assert!(!folder_closed(&app, "src"));
    assert!(!folder_closed(&app, "src/a"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_files_pane_keeps_both_ends_of_a_selection_across_closed_folders() {
    let repo = folders();
    let mut app = TestApp::launch(repo.root()).await;
    // Close src/a, then extend backwards from src/b.rs through src/a and src.
    app.keys(["ljjj<bs>", "jvk"]).await;
    let selected = |app: &TestApp| {
        let frame = app.files_pane().frame();

        app.state().selected_lines(Pane::Files, u32::from(frame.body.height))
    };
    assert_eq!(selected(&app), Some(4..6));

    app.keys(["k"]).await;
    assert_eq!(selected(&app), Some(3..6));

    app.keys(["k"]).await;
    assert_eq!(selected(&app), Some(2..6));
}
