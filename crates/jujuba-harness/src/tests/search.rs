use std::assert_matches;

use crossterm::event::KeyCode;
use itertools::Itertools as _;
use jujuba::MATCH_BACKGROUND;
use ratatui::style::Style;
use repo_fixture::TestRepo;
use rstest::rstest;

use crate::Harness;

use super::support::*;

#[tokio::test(flavor = "multi_thread")]
async fn enter_lists_the_matches_of_a_regex_from_the_selection_and_j_and_k_wrap_around_them() {
    let repo = stack();
    let mut app = Harness::launch(repo.root()).await;

    // The second line of `src/lib.rs` of the older commit, whose diff the search looks through. The matches of the
    // regex are the rows `fn a` and `fn b`, so the list starts at the second one, which is selected.
    app.keys("jljllj").await;
    app.keys("/").await;
    app.ctrl('r').await;
    app.type_text("fn").await;
    app.key(KeyCode::Enter).await;
    let status = statusline(&mut app);
    assert!(
        status.contains("› src/lib.rs › hunk 1/1 › 2")
            && focused_title(&mut app).as_deref() == Some("Search")
            && search_place(&mut app) == "2/2",
        "{}",
        app.screen()
    );
    assert_eq!(
        app.style_of("fn a").and_then(|style| style.bg),
        Some(MATCH_BACKGROUND),
        "{}",
        app.screen()
    );

    // `j` on the last match wraps around to the first one, and `k` there back to the last one.
    app.keys("j").await;
    let screen = app.screen();
    assert!(
        screen.contains("› src/lib.rs › hunk 1/1 › 1")
            && search_place(&mut app) == "1/2"
            && screen.contains("Wrapped around"),
        "{screen}"
    );
    app.keys("k").await;
    let screen = app.screen();
    assert!(
        screen.contains("› src/lib.rs › hunk 1/1 › 2") && search_place(&mut app) == "2/2",
        "{screen}"
    );
    assert!(
        screen.selected_lines().any(|line| line.contains("+fn b() {}")),
        "the list's item is selected:\n{screen}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn every_frame_of_a_reload_highlights_the_matches_on_their_own_text() {
    let lines = |prefix: &str| {
        (0..20)
            .map(|line| format!("{prefix}{line} needle\n"))
            .collect::<String>()
    };
    let repo = one_file("a.rs", &lines(""));
    let mut app = Harness::launch(repo.root()).await;
    app.keys("ljl").await;
    app.keys("/").await;
    app.type_text("needle").await;
    app.key(KeyCode::Enter).await;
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
fn highlighted_matches(app: &mut Harness) -> Vec<String> {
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

/// `/` in the evolution list searches its rows, as in every list, and the diff pane shows the entry of the match.
#[tokio::test(flavor = "multi_thread")]
async fn a_search_in_the_evolution_list_finds_its_rows() {
    let repo = rewritten_rust_files();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 40);
    app.keys("se").await;
    // The rows' columns take the widths of each list's own rows.
    let words = |row: &str| row.split('┊').flat_map(str::split_whitespace).join(" ");
    let oldest = words(&app.screen().pane("Evolution").rows.pop().unwrap_or_default());
    assert!(oldest.starts_with("1 "), "{}", app.screen());

    app.keys("/").await;
    app.ctrl('r').await;
    app.type_text("^1 ").await;
    app.key(KeyCode::Enter).await;

    let matches = app
        .screen()
        .pane("Search")
        .rows
        .iter()
        .map(|row| words(row))
        .collect_vec();
    // The match's row has the oldest row's text, whose columns the evolution list drops where they don't fit.
    assert!(
        matches.len() == 1 && matches[0].starts_with(&oldest),
        "{}",
        app.screen()
    );
    assert_eq!(evolution_place(&mut app), "Version 1 of 3", "{}", app.screen());
}

/// In the stack pane, the search looks through the commits' descriptions, and in the files pane of both commits through
/// their files' paths.
#[rstest]
#[case::commit_descriptions("", focused_commit_row, "review: mark")]
#[case::file_paths("%l", focus_path, "src/review/mark.rs")]
#[tokio::test(flavor = "multi_thread")]
async fn a_fuzzy_search_opens_its_list_at_the_best_ranked_match(
    #[case] keys: &str,
    #[case] focus: fn(&mut Harness) -> String,
    #[case] best: &str,
) {
    let repo = marks();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 30);

    app.keys(keys).await;
    app.keys("/").await;
    app.type_text("mark").await;
    assert!(app.screen().contains("· 2 matches"), "{}", app.screen());
    app.key(KeyCode::Enter).await;

    let screen = app.screen();
    assert!(search_place(&mut app) == "2/2", "{screen}");
    assert!(focus(&mut app).contains(best), "{screen}");
}

/// A repository whose older commit, "review: mark hunks", adds `src/review/mark.rs`, and whose newer commit, "remark
/// the archive", adds `src/remark.rs`, so that `mark` matches the newer commit and its file first, but ranks the older
/// ones higher, where it starts a word.
fn marks() -> TestRepo {
    TestRepo::build_once(|| {
        let mut repo = TestRepo::init();
        let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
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
/// file, the diff pane of that file shows only its lines, and the rows of the unreviewed list name `remark` twice.
#[rstest]
#[case::files_of_one_commit("l", "mark", "1/1")]
#[case::lines_of_one_file("ljjl", "mark", "1/1")]
#[case::rows_of_a_list("su", "remark", "1/2")]
#[tokio::test(flavor = "multi_thread")]
async fn the_search_looks_through_what_the_focused_pane_shows(
    #[case] keys: &str,
    #[case] query: &str,
    #[case] place: &str,
) {
    let repo = marks();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 30);

    app.keys(keys).await;
    app.keys("/").await;
    app.ctrl('r').await;
    app.type_text(query).await;
    app.key(KeyCode::Enter).await;

    assert_eq!(search_place(&mut app), place, "{}", app.screen());
}

/// `s/` lists the matches of a search in a range of several commits again after the selection left the range, whose
/// combined document the search waits for.
#[tokio::test(flavor = "multi_thread")]
async fn s_slash_lists_the_matches_of_a_range_again_after_leaving_it() {
    let repo = stack();
    let mut app = Harness::launch(repo.root()).await;
    // The lines of every file of both commits, whose combined diff has `fn c`, `fn a` and `fn b`.
    app.keys("%l%l/").await;
    app.ctrl('r').await;
    app.type_text("fn").await;
    app.key(KeyCode::Enter).await;
    let place = search_place;
    let listed = place(&mut app);
    assert!(listed.ends_with("/3"), "{}", app.screen());

    app.key(KeyCode::Esc).await;
    app.keys("Hj").await;
    app.keys("s/").await;

    assert_eq!(place(&mut app), listed, "{}", app.screen());
}

/// The search runs again when the agent changes a commit that it looks through: in the lines of the hunk of `src/c.rs`,
/// a line that the agent writes adds a match, and in the rows of the unreviewed list, the new description of the commit
/// drops the match of the old one.
#[rstest]
#[case::lines_of_a_hunk("ljl", "fn", |repo: &mut TestRepo| repo.write("src/c.rs", "fn c() {}\nfn zeta() {}\n"), 2)]
#[case::rows_of_a_list(
    "su",
    "add c",
    |repo: &mut TestRepo| {
        repo.describe(&repo.working_copy(), "second: add zeta");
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
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 30);
    app.keys(keys).await;
    app.keys("/").await;
    app.ctrl('r').await;
    app.type_text(query).await;
    app.key(KeyCode::Enter).await;
    assert_eq!(app.screen().pane("Search").rows.len(), 1, "{}", app.screen());

    change(&mut repo);

    let place = format!("/{matches}");
    app.wait_until(|screen| {
        screen
            .line_with(" Search · ")
            .is_some_and(|header| header.contains(&place))
    })
    .await;
}

/// The search prompt looks through the range of commits that the panes showed when it opened, which a new stack
/// carries: after the agent abandons one of the commits, the prompt counts the matches in the files of the others, and
/// `enter` lists them.
#[tokio::test(flavor = "multi_thread")]
async fn the_search_prompt_looks_through_its_range_in_a_new_stack() {
    let (mut repo, _) = three_commits();
    let mut app = Harness::launch(repo.root()).await;

    // The files pane of every commit, and a regex that matches the paths `o` and `m`.
    app.keys("%l").await;
    app.keys("/").await;
    app.ctrl('r').await;
    app.type_text("^[om]").await;
    app.wait_until(|screen| screen.contains("2 matches")).await;

    repo.abandon(&repo.find("oldest"));
    app.wait_until(|screen| screen.contains("1 match ")).await;
    app.key(KeyCode::Enter).await;
    let rows = app.screen().pane("Search").rows;
    assert_matches!(&rows[..], [row] if row.ends_with("path  m"), "{}", app.screen());
}

/// A search keeps its first matches in the order of the rows, up to its limit, and says that it has more. A regex that
/// matches twice in each line of two files of 6,000 lines lists each line once, and keeps the lines of the first file
/// and the first 4,000 of the second.
#[tokio::test(flavor = "multi_thread")]
async fn a_search_keeps_its_first_matches_in_order_and_says_that_it_has_more() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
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
    let mut app = Harness::launch(repo.root()).await;
    app.keys("l%l/").await;
    app.ctrl('r').await;
    app.type_text("x").await;
    app.key(KeyCode::Enter).await;

    let screen = app.screen();
    assert!(search_place(&mut app).ends_with("/10000+"), "{screen}");
    let rows = app.screen().pane("Search").rows;
    assert!(rows.first().is_some_and(|row| row.contains("a.txt:1 ")), "{screen}");
}

/// After the cursor, the search prompt shows the rest of the newest earlier query that starts with the typed text, and
/// `right` takes it.
#[tokio::test(flavor = "multi_thread")]
async fn right_takes_the_newest_query_that_starts_with_the_typed_text() {
    let repo = stack();
    let mut app = Harness::launch(repo.root()).await;
    for query in ["first", "fn"] {
        app.keys("/").await;
        app.type_text(query).await;
        app.key(KeyCode::Enter).await;
        app.key(KeyCode::Esc).await;
    }
    // The text in the search prompt, whose header, unlike the list panel's, has `fuzzy` right after `search`.
    let typed = |app: &mut Harness| app.screen().pane("Search · fuzzy").rows[0].trim().to_owned();

    app.keys("/").await;
    app.type_text("f").await;
    assert_eq!(typed(&mut app), "fn", "{}", app.screen());
    app.type_text("i").await;
    assert_eq!(typed(&mut app), "first", "{}", app.screen());
    app.key(KeyCode::Right).await;
    app.key(KeyCode::Enter).await;

    assert!(search_place(&mut app) == "1/1", "{}", app.screen());
}
