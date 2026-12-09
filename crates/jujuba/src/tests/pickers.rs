use crossterm::event::KeyCode;
use itertools::Itertools as _;
use crate::{Options, ReviewRange};
use repo_fixture::TestRepo;
use rstest::rstest;
use tempfile::TempDir;

use super::TestApp;

use super::support::*;

/// A picked base that leaves the oldest commits out of the range changes no stored comment, so a comment on the three
/// commits is on all three again with the full range.
#[tokio::test(flavor = "multi_thread")]
async fn a_picked_base_changes_no_stored_comment() {
    let (repo, _) = three_commits();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    app.resize(200, 40);
    app.keys(["%"]).await;
    write_comment(&mut app, "On all three.").await;
    app.keys(["sc"]).await;
    let rows = app.screen().pane("Comments").rows;
    app.key(KeyCode::Esc).await;
    app.settle().await;
    let written = saved_comments(state_dir.path()).await;

    app.keys([" b"]).await;
    app.type_text("@--").await;
    app.key(KeyCode::Enter).await;
    app.keys([" b"]).await;
    app.type_text("trunk()").await;
    app.key(KeyCode::Enter).await;
    app.keys(["sc"]).await;

    assert_eq!(app.screen().pane("Comments").rows, rows, "{}", app.screen());
    app.settle().await;
    assert_eq!(saved_comments(state_dir.path()).await, written);
}

/// Two instances at once, in two workspaces of a repository, keep their own views: a restart of the first restores its
/// range and selection, though the second picked another base after the first saved its view.
#[tokio::test(flavor = "multi_thread")]
async fn each_workspace_keeps_its_own_view_across_restarts() {
    let (mut repo, _) = three_commits();
    let second = repo.add_workspace("second", &repo.working_copy());
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut first = TestApp::launch_in(repo.root(), state_dir.path()).await;
    first.keys(["jj"]).await;
    let selected = focus_path(&mut first);

    let mut other = TestApp::launch_in(&second, state_dir.path()).await;
    other.keys([" b"]).await;
    other.type_text("@--").await;
    other.key(KeyCode::Enter).await;
    other.keys(["q"]).await;
    other.close().await;
    first.keys(["q"]).await;
    first.close().await;

    let mut first = TestApp::launch_in(repo.root(), state_dir.path()).await;
    let screen = first.screen();
    assert!(screen.contains("· trunk()"), "{screen}");
    assert_eq!(focus_path(&mut first), selected, "{screen}");
}

/// A switch to another workspace and back restores the view of the first workspace, which the other workspace's view
/// doesn't replace.
#[tokio::test(flavor = "multi_thread")]
async fn a_switch_to_another_workspace_and_back_restores_the_view() {
    let (mut repo, _) = three_commits();
    repo.add_workspace("second", &repo.working_copy());
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["jj"]).await;
    let selected = focus_path(&mut app);

    app.keys([" w"]).await;
    app.type_text("second").await;
    app.key(KeyCode::Enter).await;
    app.wait_until(|screen| screen.contains("Reviewing the workspace second"))
        .await;
    app.keys(["k"]).await;
    app.keys([" w"]).await;
    app.type_text("default").await;
    app.key(KeyCode::Enter).await;
    app.settle().await;

    assert_eq!(focus_path(&mut app), selected, "{}", app.screen());
}

#[tokio::test(flavor = "multi_thread")]
async fn enter_in_the_head_picker_before_the_revset_resolves_picks_it_once_it_resolves() {
    let repo = stack();
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(200, 40);

    app.keys([" h"]).await;
    // The keys arrive before the worker resolved the query, as when the user types ahead.
    for character in "@-".chars() {
        key_ahead(&mut app, KeyCode::Char(character));
    }
    key_ahead(&mut app, KeyCode::Enter);
    app.settle().await;
    let screen = app.screen();
    assert!(screen.pane("Stack").header.contains(" · trunk()..@-"), "{screen}");

    // The picker is closed, so the keys reach the tree rather than a query.
    app.keys(["su"]).await;
    assert_eq!(
        focused_title(&mut app).as_deref(),
        Some("Unreviewed"),
        "{}",
        app.screen()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_switch_from_the_oldest_commit_of_a_long_stack_shows_the_short_stack() {
    let (repo, _other) = long_stack_and_a_short_one();
    let mut app = TestApp::launch(repo.root()).await;

    // The oldest of the six commits.
    app.keys(["jjjjj"]).await;
    let screen = app.screen();
    assert!(shows_entry(&screen, "file1.rs"), "{screen}");

    app.keys([" w"]).await;
    app.type_text("oth").await;
    app.key(KeyCode::Enter).await;
    let screen = app.screen();

    assert!(screen.contains("short stack"), "{screen}");
}

/// A repository with six commits on `trunk()`, the newest of which is the working-copy commit, and a workspace `other`
/// with one commit of its own on `trunk()` below its working-copy commit.
fn long_stack_and_a_short_one() -> (TestRepo, std::path::PathBuf) {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    repo.set_trunk(&trunk);
    let mut parent = trunk.clone();
    for number in 1..=6 {
        let path = format!("file{number}.rs");
        parent = repo.commit(
            &[&parent],
            &format!("commit {number}"),
            &[(path.as_str(), Some("fn f() {}\n"))],
        );
    }
    repo.edit(&parent);
    let short = repo.commit(&[&trunk], "short stack", &[("short.rs", Some("fn short() {}\n"))]);
    let other = repo.add_workspace("other", &short);

    (repo, other)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_base_that_moves_above_the_selected_range_shows_the_shorter_stack() {
    let (repo, _other) = long_stack_and_a_short_one();
    let mut app = TestApp::launch(repo.root()).await;

    // The two oldest commits.
    app.keys(["jjjjvj"]).await;

    // The base moves up, so that the range has two commits.
    // The stack pane is wide enough for its header to show the range.
    app.resize(200, 40);
    app.keys([" b"]).await;
    app.type_text("@--").await;
    app.key(KeyCode::Enter).await;
    let screen = app.screen();

    assert!(screen.pane("Stack").header.contains(" 0/4 "), "{screen}");
}

/// The titles of `titles` in the order in which `lines` show them.
fn titles_in_order<'a>(lines: &[String], titles: &[&'a str]) -> Vec<&'a str> {
    lines
        .iter()
        .filter_map(|line| titles.iter().copied().find(|title| line.contains(title)))
        .collect()
}

/// The stack pane shows the branch's commits and, below them, its base, which for `upper`, the branch stacked on
/// `lower`, is `lower 2`. The review counts the description and the hunk of each of the branch's two commits.
#[tokio::test(flavor = "multi_thread")]
async fn a_picked_branch_shows_its_commits_and_its_name() {
    let (repo, _) = stacked_branches();
    let mut app = TestApp::launch(repo.root()).await;
    // The stack pane is wide enough for its header to name the branch.
    app.resize(200, 40);
    assert_eq!(stacked_titles(&mut app), ["elsewhere"], "{}", app.screen());

    pick_branch(&mut app, "upper").await;

    let screen = app.screen();
    assert_eq!(stacked_titles(&mut app), ["upper 2", "upper 1", "lower 2"], "{screen}");
    assert!(screen.pane("Stack").header.contains(" 0/4 "), "{screen}");
    assert!(screen.pane("Stack").header.contains(" · upper"), "{screen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_branch_picker_selects_the_branch_under_review_in_its_place() {
    let (repo, _) = stacked_branches();
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(200, 40);
    pick_branch(&mut app, "upper").await;

    app.keys([" B"]).await;
    let screen = app.wait_until(|screen| screen.contains("2 bookmarks")).await;

    // The branch shows once, as its entry with its commits, rather than as a row of its own above the others.
    let rows = screen.pane("Branch").rows;
    let upper = rows.iter().filter(|row| row.contains(" upper")).collect_vec();
    assert!(
        matches!(upper[..], [row] if row.contains("· current") && row.contains("commits")),
        "{screen}"
    );
    assert!(
        screen
            .selected_lines()
            .any(|line| line.contains(" upper") && line.contains("· current")),
        "{screen}"
    );
}

/// Two stacked branches on `trunk()`: `lower` with two commits, and `upper` with two commits on it. The working-copy
/// commit is a commit of its own on `trunk()`.
fn stacked_branches() -> (TestRepo, [repo_fixture::Commit; 4]) {
    let repo = TestRepo::build_once(|| {
        let mut repo = TestRepo::init();
        let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
        repo.set_trunk(&trunk);
        let lower_1 = repo.commit(&[&trunk], "lower 1", &[("l1", Some("1\n"))]);
        let lower_2 = repo.commit(&[&lower_1], "lower 2", &[("l2", Some("2\n"))]);
        let upper_1 = repo.commit(&[&lower_2], "upper 1", &[("u1", Some("1\n"))]);
        let upper_2 = repo.commit(&[&upper_1], "upper 2", &[("u2", Some("2\n"))]);
        repo.set_bookmark("lower", &lower_2);
        repo.set_bookmark("upper", &upper_2);
        let elsewhere = repo.commit(&[&trunk], "elsewhere", &[("e", Some("e\n"))]);
        repo.edit(&elsewhere);

        repo
    });
    let commits = ["lower 1", "lower 2", "upper 1", "upper 2"].map(|description| repo.find(description));

    (repo, commits)
}

/// The titles of the commits that the stack pane shows, of those of [`stacked_branches`].
fn stacked_titles(app: &mut TestApp) -> Vec<&'static str> {
    titles_in_order(
        &app.screen().pane("Stack").rows,
        &["upper 2", "upper 1", "lower 2", "lower 1", "elsewhere"],
    )
}

/// Picks the branch that `query` matches best in the branch picker.
async fn pick_branch(app: &mut TestApp, query: &str) {
    app.keys([" B"]).await;
    app.type_text(query).await;
    app.key(KeyCode::Enter).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_command_line_names_the_branch_to_review() {
    let (repo, _) = stacked_branches();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_with(Options {
        review_range: ReviewRange::Branch("lower".to_owned()),
        ..TestApp::options(repo.root(), state_dir.path())
    })
    .await;

    assert_eq!(stacked_titles(&mut app), ["lower 2", "lower 1"], "{}", app.screen());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_base_shows_the_range_also_after_a_restart() {
    let (repo, _) = stacked_branches();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    app.resize(200, 40);
    pick_branch(&mut app, "upper").await;

    app.keys([" b"]).await;
    app.type_text("trunk()").await;
    app.key(KeyCode::Enter).await;
    let screen = app.screen();
    assert_eq!(
        stacked_titles(&mut app),
        ["upper 2", "upper 1", "lower 2", "lower 1"],
        "{screen}"
    );
    assert!(
        screen.pane("Stack").header.contains(" · trunk()..bookmarks("),
        "{screen}"
    );
    // The selection on a commit of the branch comes back too, once the branch's stack replaced the default one.
    app.click_on("upper 1").await;
    let selected = focus_path(&mut app);
    let mut app = restart(app, repo.root(), state_dir.path()).await;
    app.resize(200, 40);
    let screen = app.screen();
    assert_eq!(
        stacked_titles(&mut app),
        ["upper 2", "upper 1", "lower 2", "lower 1"],
        "{screen}"
    );
    assert!(
        screen.pane("Stack").header.contains(" · trunk()..bookmarks("),
        "{screen}"
    );
    assert_eq!(focus_path(&mut app), selected, "{screen}");

    // A picked branch survives a restart too.
    pick_branch(&mut app, "lower").await;
    let mut app = restart(app, repo.root(), state_dir.path()).await;
    app.resize(200, 40);
    let screen = app.screen();
    assert_eq!(stacked_titles(&mut app), ["lower 2", "lower 1"], "{screen}");
    assert!(screen.pane("Stack").header.contains(" · lower"), "{screen}");
}

#[rstest]
#[case::stack_first(true)]
#[case::review_first(false)]
#[tokio::test(flavor = "multi_thread")]
async fn a_saved_range_that_no_longer_resolves_gives_way_to_the_default_range(#[case] stack_first: bool) {
    let mut repo = stack();
    let base = repo.working_copy();
    repo.set_bookmark("base", &base);
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    app.resize(200, 40);
    pick_range_end(&mut app, 'b', "base").await;
    assert!(
        app.screen().pane("Stack").header.contains(" · base..heads(@::)"),
        "{}",
        app.screen()
    );
    app.close().await;
    repo.delete_bookmark("base");

    // The default range of the command line loads first, and then the saved range, which fails.
    let mut app = launch_in_order(TestApp::options(repo.root(), state_dir.path()), stack_first).await;
    // The stack pane is wide enough for its header to show the range beside the error of the saved range.
    app.resize(260, 40);

    let screen = app.screen();
    assert!(
        screen.pane("Stack").header.contains(" · trunk()..heads(@::)"),
        "{screen}"
    );
    assert!(
        screen.contains("second: add c") && screen.contains("first: add b"),
        "{screen}"
    );
}

/// Types `revset` in the picker of `end` of the range, `b` or `h`, in place of the revset that it starts with, and
/// picks it.
async fn pick_range_end(app: &mut TestApp, end: char, revset: &str) {
    app.keys([&format!(" {end}")]).await;
    app.type_text(revset).await;
    app.key(KeyCode::Enter).await;
    app.settle().await;
}
