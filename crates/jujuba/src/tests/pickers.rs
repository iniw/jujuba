use std::assert_matches;

use crossterm::event::KeyCode;
use itertools::Itertools as _;
use keymap::ListKind;
use repo_fixture::TestRepo;
use review::Progress;
use rstest::rstest;
use tempfile::TempDir;

use super::{TestApp, support::*};
use crate::{
    Focused, Info, Notice, Options, Pane, ReviewRange,
    app::{PickerRow, PickerState},
    models::{FilesLine, PaneModel, RangeLabel, StackLine},
};

/// The range label of the stack pane header as a plain string.
fn range_label(app: &TestApp) -> String {
    match app.stack_pane().header().range {
        RangeLabel::Branch(name) => name.to_owned(),
        RangeLabel::Revsets(Some(revset)) => revset.pieces().map(|(text, _)| text).collect(),
        RangeLabel::Revsets(None) => String::new(),
    }
}

/// The titles of the commits and base commits shown in the stack pane, in display order.
fn stack_titles(app: &TestApp) -> Vec<&str> {
    app.stack_pane()
        .lines()
        .filter_map(|line| match line {
            StackLine::Commit { title, .. } | StackLine::Base { title, .. } => Some(title),
            StackLine::Comment { .. } => None,
        })
        .collect()
}

/// A picked base that leaves the oldest commits out of the range changes no stored comment, so a comment on the three
/// commits is on all three again with the full range.
#[tokio::test(flavor = "multi_thread")]
async fn a_picked_base_changes_no_stored_comment() {
    let (repo, _) = three_commits();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    app.resize(200, 40);
    app.keys(["%"]).await;
    app.write_comment("On all three.").await;
    app.keys(["sc"]).await;
    let rows = app.list_panel().lines().map(|line| line.row.plain_text()).collect_vec();
    app.keys(["<esc>"]).await;
    let written = TestApp::saved_comments(state_dir.path()).await;

    app.keys([
        // Pick `@--` as base, then restore `trunk()` as base, and reopen the comments list.
        " b", "@--", "<enter>", " b", "trunk()", "<enter>", "sc",
    ])
    .await;

    let after = app.list_panel().lines().map(|line| line.row.plain_text()).collect_vec();
    assert_eq!(after, rows);
    assert_eq!(TestApp::saved_comments(state_dir.path()).await, written);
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
    let selected = first.selection();

    let mut other = TestApp::launch_in(&second, state_dir.path()).await;
    other.keys([" b", "@--", "<enter>", "q"]).await;
    other.close().await;
    first.keys(["q"]).await;
    first.close().await;

    let first = TestApp::launch_in(repo.root(), state_dir.path()).await;
    assert!(range_label(&first).starts_with("trunk()"), "{}", range_label(&first));
    assert_eq!(first.selection(), selected);
}

/// A switch to another workspace and back restores the view of the first workspace, which the other workspace's view
/// doesn't replace.
#[tokio::test(flavor = "multi_thread")]
async fn a_switch_to_another_workspace_and_back_restores_the_view() {
    let (mut repo, _) = three_commits();
    repo.add_workspace("second", &repo.working_copy());
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["jj"]).await;
    let selected = app.selection();

    app.keys([" w", "second", "<enter>"]).await;
    app.wait_until_state(|app| matches!(app.notice(), Some(Notice::Info(Info::Switched(name))) if name == "second"))
        .await;
    app.keys([
        // Move in the second workspace, then switch back to `default`.
        "k", " w", "default", "<enter>",
    ])
    .await;

    assert_eq!(app.selection(), selected);
}

#[tokio::test(flavor = "multi_thread")]
async fn enter_in_the_head_picker_before_the_revset_resolves_picks_it_once_it_resolves() {
    let repo = stack();
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(200, 40);

    app.keys([" h"]).await;
    // The keys arrive before the worker resolved the query, as when the user types ahead.
    for character in "@-".chars() {
        app.key_ahead(KeyCode::Char(character));
    }

    app.key_ahead(KeyCode::Enter);
    app.settle().await;
    assert_eq!(range_label(&app), "trunk()..@-");

    // The picker is closed, so the keys reach the tree rather than a query.
    app.keys(["sr"]).await;
    assert_eq!(app.selection().focused, Focused::Pane(Pane::List));
    assert_eq!(app.list_panel().header().kind, ListKind::Unreviewed);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_switch_from_the_oldest_commit_of_a_long_stack_shows_the_short_stack() {
    let (repo, _other) = long_stack_and_a_short_one();
    let mut app = TestApp::launch(repo.root()).await;

    // Move to the oldest of the six commits.
    app.keys(["jjjjj"]).await;
    assert!(
        app.files_pane()
            .lines()
            .any(|line| matches!(line, FilesLine::File { path, .. } if path.as_ref() == "file1.rs"))
    );

    app.keys([" w", "oth", "<enter>"]).await;

    assert!(stack_titles(&app).contains(&"short stack"), "{:?}", stack_titles(&app));
}

/// A repository with six commits on `trunk()`, the newest of which is the working-copy commit, and a workspace `other`
/// with one commit of its own on `trunk()` below its working-copy commit.
fn long_stack_and_a_short_one() -> (TestRepo, std::path::PathBuf) {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[]);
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

    app.keys([
        // Select the two oldest commits, then move the base up so the range has two commits.
        "jjjj", "vj", " b", "@--", "<enter>",
    ])
    .await;

    assert_eq!(app.review_progress(), Progress::known(0, 4));
}

/// The stack pane shows the branch's commits and, below them, its base, which for `upper`, the branch stacked on
/// `lower`, is `lower 2`. The review counts the description and the hunk of each of the branch's two commits.
#[tokio::test(flavor = "multi_thread")]
async fn a_picked_branch_shows_its_commits_and_its_name() {
    let (repo, _) = stacked_branches();
    let mut app = TestApp::launch(repo.root()).await;
    assert_eq!(stack_titles(&app), ["elsewhere"]);

    app.keys([" B", "upper", "<enter>"]).await;

    assert_eq!(stack_titles(&app), ["upper 2", "upper 1", "lower 2"]);
    assert_eq!(app.review_progress(), Progress::known(0, 4));
    assert_eq!(range_label(&app), "upper");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_branch_picker_selects_the_branch_under_review_in_its_place() {
    let (repo, _) = stacked_branches();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys([
        // Pick the `upper` branch, then reopen the branch picker.
        " B", "upper", "<enter>", " B",
    ])
    .await;
    app.wait_until_state(|app| matches!(app.picker(), Some(PickerState::Branch(picker)) if picker.count() == 2))
        .await;

    // The branch shows once, as its entry with its commits, rather than as a row of its own above the others.
    let picker = app.picker().expect("the branch picker is open");
    let (rows, selected) = picker.rows();
    let upper_rows = rows
        .iter()
        .filter(|row| matches!(row, PickerRow::Branch(branch) if branch.name == "upper"))
        .collect_vec();
    assert_matches!(upper_rows.as_slice(), [PickerRow::Branch(branch)] if branch.commit_count > 0);
    assert_matches!(&rows[selected], PickerRow::Branch(branch) if branch.name == "upper");
}

/// Two stacked branches on `trunk()`: `lower` with two commits, and `upper` with two commits on it. The working-copy
/// commit is a commit of its own on `trunk()`.
fn stacked_branches() -> (TestRepo, [repo_fixture::Commit; 4]) {
    let repo = TestRepo::build_once(|| {
        let mut repo = TestRepo::init();
        let trunk = repo.commit(&[], "trunk", &[]);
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

#[tokio::test(flavor = "multi_thread")]
async fn the_command_line_names_the_branch_to_review() {
    let (repo, _) = stacked_branches();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let app = TestApp::launch_with(Options {
        review_range: ReviewRange::Branch("lower".to_owned()),
        ..TestApp::options(repo.root(), state_dir.path())
    })
    .await;

    assert_eq!(stack_titles(&app), ["lower 2", "lower 1", "trunk"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_base_shows_the_range_also_after_a_restart() {
    let (repo, _) = stacked_branches();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    app.keys([
        // Pick the `upper` branch, then change the base to `trunk()`.
        " B", "upper", "<enter>", " b", "trunk()", "<enter>",
    ])
    .await;
    assert_eq!(stack_titles(&app), ["upper 2", "upper 1", "lower 2", "lower 1"]);
    assert!(
        range_label(&app).starts_with("trunk()..bookmarks("),
        "{}",
        range_label(&app)
    );

    // The selection on a commit of the branch comes back too, once the branch's stack replaced the default one.
    app.click_on("upper 1").await;
    let selected = app.selection();
    let mut app = app.restart(repo.root(), state_dir.path()).await;
    assert_eq!(stack_titles(&app), ["upper 2", "upper 1", "lower 2", "lower 1"]);
    assert!(
        range_label(&app).starts_with("trunk()..bookmarks("),
        "{}",
        range_label(&app)
    );
    assert_eq!(app.selection(), selected);

    // A picked branch survives a restart too.
    app.keys([" B", "lower", "<enter>"]).await;
    let app = app.restart(repo.root(), state_dir.path()).await;
    assert_eq!(stack_titles(&app), ["lower 2", "lower 1", "trunk"]);
    assert_eq!(range_label(&app), "lower");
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
    app.keys([" b", "base", "<enter>"]).await;
    assert_eq!(range_label(&app), "base..heads(@::)");
    app.close().await;
    repo.delete_bookmark("base");

    // The default range of the command line loads first, and then the saved range, which fails.
    let app = TestApp::launch_in_order(TestApp::options(repo.root(), state_dir.path()), stack_first).await;

    assert_eq!(range_label(&app), "trunk()..heads(@::)");
    assert_eq!(stack_titles(&app), ["second: add c", "first: add b"]);
}
