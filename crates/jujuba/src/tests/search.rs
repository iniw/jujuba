use std::assert_matches;

use diff::RowKind;
use itertools::Itertools as _;
use keymap::ListKind;
use model::{LineNumber, RepoPath, Side};
use ratatui::style::Style;
use repo_fixture::TestRepo;
use rstest::rstest;

use super::{TestApp, support::*};
use crate::{
    Focused, Info, Notice, Pane,
    models::{PaneModel, PathStep, SearchTarget, StackLine},
    view::MATCH_BACKGROUND,
};

#[tokio::test(flavor = "multi_thread")]
async fn enter_lists_the_matches_of_a_regex_from_the_selection_and_j_and_k_wrap_around_them() {
    let repo = stack();
    let mut app = TestApp::launch(repo.root()).await;
    // The second line of `src/lib.rs` of the older commit, whose diff the search looks through. The matches of the
    // regex are the rows `fn a` and `fn b`, so the list starts at the second one, which is selected.
    app.keys(["ljllj/fn<enter>"]).await;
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
    assert_eq!(app.selection().focused, Focused::Pane(Pane::List));
    let header = app.list_panel().header();
    assert_eq!(header.kind, ListKind::Search);
    assert_eq!(header.search_place.as_deref(), Some("2/2"));
    assert_eq!(
        app.style_of("fn a").and_then(|style| style.bg),
        Some(MATCH_BACKGROUND),
        "{}",
        app.screen()
    );

    // `j` on the last match wraps around to the first one, and `k` there back to the last one.
    app.keys(["j"]).await;
    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("src/lib.rs")),
            PathStep::Hunk { index: 0, count: 1 },
            PathStep::Line {
                side: Side::New,
                number: LineNumber::new(1),
            },
        ]
    );
    assert_eq!(app.list_panel().header().search_place.as_deref(), Some("1/2"));
    assert_matches!(app.notice(), Some(Notice::Info(Info::Wrapped(_))));

    app.keys(["k"]).await;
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
    assert_eq!(app.list_panel().header().search_place.as_deref(), Some("2/2"));
}

#[tokio::test(flavor = "multi_thread")]
async fn every_frame_of_a_reload_highlights_the_matches_on_their_own_text() {
    let lines = |prefix: &str| {
        (0..20)
            .map(|line| format!("{prefix}{line} needle\n"))
            .collect::<String>()
    };
    let repo = one_file("a.rs", &lines(""));
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["ljl/needle<enter>"]).await;
    assert!(!highlighted_matches(&mut app).is_empty(), "{}", app.screen());

    // Each rewrite moves the matches within their lines and adds lines above them.
    for (index, prefix) in ["moved ", "moved further ", "x"].into_iter().enumerate() {
        repo.write("a.rs", &format!("{}{}", "// above\n".repeat(index + 1), lines(prefix)));
        let mut misplaced = Vec::new();
        let new_text = format!("{prefix}0 needle");
        // Until the new text shows, and the new search that the reload starts ends.
        app.wait_until_checking(
            |screen| screen.contains(&new_text),
            |app| {
                let runs = highlighted_matches(app);

                if runs.iter().any(|run| run != "needle") {
                    misplaced.push(format!("{runs:?}\n{}", app.screen()));
                }
            },
        )
        .await;
        assert!(misplaced.is_empty(), "{}", misplaced.join("\n"));
        assert_eq!(
            highlighted_matches(&mut app).len(),
            20,
            "the new matches show:\n{}",
            app.screen()
        );
    }
}

/// The texts of the runs of cells that the screen highlights as matches of the search.
fn highlighted_matches(app: &mut TestApp) -> Vec<String> {
    let mut runs = Vec::new();
    for row in app.cells() {
        let mut run = String::new();
        for (symbol, style) in row.iter().chain([&(" ".to_owned(), Style::new())]) {
            if style.bg == Some(MATCH_BACKGROUND) {
                run.push_str(symbol);
            } else if !run.is_empty() {
                runs.push(std::mem::take(&mut run));
            }
        }
    }

    runs
}

/// In the stack pane, the search looks through the commits' descriptions, and in the files pane of both commits through
/// their files' paths.
#[rstest]
#[case::commit_descriptions("", None, Some("review: mark hunks"))]
#[case::file_paths("%l", Some("src/review/mark.rs"), None)]
#[tokio::test(flavor = "multi_thread")]
async fn a_fuzzy_search_opens_its_list_at_the_best_ranked_match(
    #[case] keys: &str,
    #[case] expected_file: Option<&str>,
    #[case] expected_title: Option<&str>,
) {
    let repo = marks();
    let mut app = TestApp::launch(repo.root()).await;

    app.keys([
        // Move to the tested pane and open fuzzy search with "mark".
        keys,
        "/<c-r>mark",
    ])
    .await;
    assert_eq!(
        app.state()
            .search_prompt()
            .and_then(|prompt| prompt.preview_matches())
            .map(<[_]>::len),
        Some(2)
    );
    app.keys(["<enter>"]).await;

    assert_eq!(app.list_panel().header().search_place.as_deref(), Some("2/2"));

    if let Some(file) = expected_file {
        assert_eq!(
            app.selection().head.after_commit(),
            [PathStep::File(RepoPath::new(file))]
        );
    }

    if let Some(expected) = expected_title {
        assert!(app.stack_pane().lines().any(|line| {
            matches!(
                line,
                StackLine::Commit { title, state, .. } if title == expected && state.is_selected
            )
        }));
    }
}

/// A repository whose older commit, "review: mark hunks", adds `src/review/mark.rs`, and whose newer commit, "remark
/// the archive", adds `src/remark.rs`, so that `mark` matches the newer commit and its file first, but ranks the older
/// ones higher, where it starts a word.
fn marks() -> TestRepo {
    TestRepo::build_once(|| {
        let mut repo = TestRepo::init();
        let trunk = repo.commit(&[], "trunk", &[]);
        repo.set_trunk(&trunk);
        let older = repo.commit(
            &[&trunk],
            "review: mark hunks",
            &[("src/review/mark.rs", Some("fn mark() {}\n"))],
        );
        let newer = repo.commit(
            &[&older],
            "remark the archive",
            &[("src/remark.rs", Some("fn remark() {}\n"))],
        );
        repo.edit(&newer);

        repo
    })
}

/// The search looks through what the pane with the focus shows: the files pane of the newer commit lists only its own
/// file, the diff pane of that file shows only its lines, and the rows of the unreviewed list name `mark` twice.
#[rstest]
#[case::files_of_one_commit("l", "mark", "1/1")]
#[case::lines_of_one_file("ljjl", "mark", "1/1")]
#[case::rows_of_a_list("sr", "mark", "1/2")]
#[tokio::test(flavor = "multi_thread")]
async fn the_search_looks_through_what_the_focused_pane_shows(
    #[case] keys: &str,
    #[case] query: &str,
    #[case] place: &str,
) {
    let repo = marks();
    let mut app = TestApp::launch(repo.root()).await;

    app.keys([keys, "/", query, "<enter>"]).await;

    assert_eq!(app.list_panel().header().search_place.as_deref(), Some(place));
}

/// `s/` lists the matches of a search in a range of several commits again after the selection left the range, whose
/// combined document the search waits for.
#[tokio::test(flavor = "multi_thread")]
async fn s_slash_lists_the_matches_of_a_range_again_after_leaving_it() {
    let repo = stack();
    let mut app = TestApp::launch(repo.root()).await;
    // The lines of every file of both commits, whose combined diff has `fn c`, `fn a` and `fn b`.
    app.keys(["%l%l/fn<enter>"]).await;
    let listed = app.list_panel().header().search_place;
    assert!(
        listed.as_deref().is_some_and(|place| place.ends_with("/3")),
        "{listed:?}"
    );

    app.keys(["<esc>Hj"]).await;
    // Leaving the range drops its combined document, yet resolved search targets keep their paths without loaded rows.
    let actual = app
        .search()
        .expect("a search ran")
        .targets()
        .map(|target| match target {
            SearchTarget::Diff { path, row: None, .. } => path.as_ref(),
            other => panic!("expected unloaded diff target, got {other:?}"),
        })
        .collect_vec();
    assert_eq!(actual, ["src/c.rs", "src/lib.rs", "src/lib.rs"]);

    app.keys(["s/"]).await;

    assert_eq!(app.list_panel().header().search_place, listed);
}

/// The search runs again when the agent changes a commit that it looks through: in the lines of the hunk of `src/c.rs`,
/// a line that the agent writes adds a match, and in the rows of the unreviewed list, removing `src/c.rs` drops its
/// match.
#[rstest]
#[case::lines_of_a_hunk("kljl", "fn", |repo: &mut TestRepo| repo.write("src/c.rs", "fn c() {}\nfn zeta() {}\n"), 2)]
#[case::rows_of_a_list(
    "sr",
    "c\\.rs",
    |repo: &mut TestRepo| {
        std::fs::remove_file(repo.root().join("src/c.rs")).expect("src/c.rs can be removed");
    },
    0
)]
#[tokio::test(flavor = "multi_thread")]
async fn the_search_runs_again_when_the_commits_that_it_looks_through_change(
    #[case] keys: &str,
    #[case] query: &str,
    #[case] change: fn(&mut TestRepo),
    #[case] matches: usize,
) {
    let mut repo = stack();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys([keys, "/", query, "<enter>"]).await;
    assert_eq!(app.list_panel().len(), 1);

    change(&mut repo);

    app.wait_until_state(|app| app.list_panel().header().len == matches)
        .await;
}

/// The search prompt looks through the range of commits that the panes showed when it opened, which a new stack
/// carries: after the agent abandons one of the commits, the prompt counts the matches in the files of the others, and
/// `enter` lists them.
#[tokio::test(flavor = "multi_thread")]
async fn the_search_prompt_looks_through_its_range_in_a_new_stack() {
    let (mut repo, _) = three_commits();
    let mut app = TestApp::launch(repo.root()).await;

    // The files pane of every commit, and a regex that matches the paths `o` and `m`.
    app.keys(["%l/^[om]"]).await;
    app.wait_until_state(|app| {
        app.state()
            .search_prompt()
            .and_then(|prompt| prompt.preview_matches())
            .is_some_and(|matches| matches.len() == 2)
    })
    .await;

    repo.abandon(&repo.find("oldest"));
    app.wait_until_state(|app| {
        app.state()
            .search_prompt()
            .and_then(|prompt| prompt.preview_matches())
            .is_some_and(|matches| matches.len() == 1)
    })
    .await;
    app.keys(["<enter>"]).await;
    let targets = app.search().expect("a search ran").targets().collect_vec();
    assert_matches!(targets.as_slice(), [SearchTarget::Path { path, .. }] if path.as_ref() == "m");
}

/// A search keeps its first matches in the order of the rows, up to its limit, and says that it has more. A regex that
/// matches twice in each line of two files of 6,000 lines lists each line once, and keeps the lines of the first file
/// and the first 4,000 of the second.
#[tokio::test(flavor = "multi_thread")]
async fn a_search_keeps_its_first_matches_in_order_and_says_that_it_has_more() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[]);
    repo.set_trunk(&trunk);
    let lines = |name: &str| {
        (0..6_000)
            .map(|line| format!("{name} {line} x x\n"))
            .collect::<String>()
    };
    let (first, second) = (lines("first"), lines("second"));
    let commit = repo.commit(
        &[&trunk],
        "add two files",
        &[("a.txt", Some(first.as_str())), ("b.txt", Some(second.as_str()))],
    );
    repo.edit(&commit);
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["l%l/x<enter>"]).await;

    let search = app.search().expect("a search ran");
    assert_eq!(search.matches.len(), 10_000);
    assert!(search.is_truncated());
    assert_matches!(
        search.targets().next(),
        Some(SearchTarget::Diff {
            path,
            row: Some((RowKind::Added { new }, _)),
            ..
        }) if path.as_ref() == "a.txt" && new == LineNumber::new(1)
    );
}

/// After the cursor, the search prompt shows the rest of the newest earlier query that starts with the typed text, and
/// `right` takes it.
#[tokio::test(flavor = "multi_thread")]
async fn right_takes_the_newest_query_that_starts_with_the_typed_text() {
    let repo = stack();
    let mut app = TestApp::launch(repo.root()).await;
    for query in ["first", "fn"] {
        app.keys([&format!("/{query}<enter><esc>")]).await;
    }

    app.keys(["/f"]).await;
    assert_eq!(app.state().search_completion(), Some("n"));
    app.keys(["i"]).await;
    assert_eq!(app.state().search_completion(), Some("rst"));
    app.keys(["<right><enter>"]).await;

    assert_eq!(app.list_panel().header().search_place.as_deref(), Some("1/1"));
}

/// The search list of a range drops the search's document while a list over it selects outside the range, and `esc`
/// back to the search list searches again, which selects the match at its place once the matches arrive.
#[tokio::test(flavor = "multi_thread")]
async fn esc_back_to_the_search_list_of_a_range_selects_its_match_again() {
    let repo = stack();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["%l%l/fn<enter>", "j"]).await;
    let on_match = app.selection();
    let place = app.list_panel().header().search_place;

    app.keys(["sr", "<esc>"]).await;

    assert_eq!(app.selection(), on_match);
    assert_eq!(app.list_panel().header().search_place, place);
}
