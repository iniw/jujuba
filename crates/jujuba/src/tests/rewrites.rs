use crossterm::event::KeyCode;
use itertools::Itertools as _;
use crate::Event;
use repo_fixture::TestRepo;
use rstest::rstest;
use tempfile::TempDir;

use super::{TestApp, Screen};

use super::support::*;

#[tokio::test(flavor = "multi_thread")]
async fn the_agent_writes_a_file_and_the_unchanged_hunks_stay_reviewed() {
    let repo = two_hunks();
    let mut app = TestApp::launch(repo.root()).await;

    // From the commit to the first hunk of the file.
    app.keys(["ljl"]).await;
    app.keys(["r"]).await;
    app.wait_until(|screen| screen.pane("Stack").header.contains(" 1/3 "))
        .await;

    repo.write("f", &lines(&[(2, "two"), (18, "EIGHTEEN")]));
    let screen = app.wait_for("+EIGHTEEN").await;

    assert!(
        screen.line_with("@@ -1,5").is_some_and(|line| line.contains('✓')),
        "the first hunk didn't change, so it stays reviewed:\n{screen}"
    );
    assert!(
        screen.line_with("@@ -15,").is_some_and(|line| line.contains('○')),
        "the second hunk changed, so it isn't reviewed:\n{screen}"
    );
    assert!(screen.pane("Stack").header.contains(" 1/3 "), "{screen}");
}

/// When the working-copy commit moves to another branch, the review of the commits that both branches have stays,
/// and that of the commits of the first branch leaves with them and comes back with them.
#[tokio::test(flavor = "multi_thread")]
async fn the_review_of_a_branch_leaves_and_comes_back_with_its_commits() {
    let mut repo = branches_on_alpha();
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(160, 40);
    // A comment on each commit, and a mark on the file of each, which moves the selection on.
    for commit in 0..3 {
        press(&mut app, &format!("Hzg\x1b{}", "j".repeat(commit))).await;
        write_comment(&mut app, "On the commit.").await;
        app.keys(["ljr"]).await;
    }
    // The list panel shows the comments list from here on.
    app.keys(["sc\x1b"]).await;
    let screen = app.screen();
    let alpha = stack_row(&screen, "alpha").expect("the stack shows alpha");
    assert!(
        alpha.trim_start().starts_with("1/2 ") && comment_count(&screen) == "3",
        "{screen}"
    );

    repo.edit(&repo.find("echo"));
    let screen = app
        .wait_until(|screen| stack_row(screen, "echo").is_some() && stack_row(screen, "charlie").is_none())
        .await;
    assert_eq!(stack_row(&screen, "alpha"), Some(alpha.clone()), "{screen}");
    assert_eq!(comment_count(&screen), "1", "{screen}");

    repo.edit(&repo.find("charlie"));
    let screen = app
        .wait_until(|screen| {
            ["bravo", "charlie"]
                .iter()
                .all(|name| stack_row(screen, name).is_some_and(|row| row.trim_start().starts_with("1/2 ")))
        })
        .await;
    assert_eq!(stack_row(&screen, "alpha"), Some(alpha), "{screen}");
    assert_eq!(comment_count(&screen), "3", "{screen}");
}

/// A trunk with `alpha` on it, and two branches on `alpha`: `bravo` and `charlie`, with the working-copy commit on
/// `charlie`, and `delta` and `echo`. Each commit adds a Rust file named after it.
fn branches_on_alpha() -> TestRepo {
    TestRepo::build_once(|| {
        let mut repo = TestRepo::init();
        let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
        repo.set_trunk(&trunk);
        let mut on_alpha = Vec::new();
        let alpha = repo.commit(&[&trunk], "alpha", &[("alpha.rs", Some("alpha\n"))]);
        for branch in [["bravo", "charlie"], ["delta", "echo"]] {
            let mut parent = alpha.clone();
            for name in branch {
                parent = repo.commit(&[&parent], name, &[(&format!("{name}.rs"), Some(&format!("{name}\n")))]);
            }
            on_alpha.push(parent);
        }
        repo.edit(&on_alpha[0]);

        repo
    })
}

/// The row of the stack pane that shows the commit `description`, without its borders and the padding between its
/// fields, if the pane shows it.
fn stack_row(screen: &Screen, description: &str) -> Option<String> {
    screen
        .pane("Stack")
        .rows
        .into_iter()
        .find(|row| row.contains(description))
        .map(|row| row.split('┊').flat_map(str::split_whitespace).join(" "))
}

/// A comment on a commit that the agent squashes into its parent shows on the parent, and the hunk that the user
/// reviewed in the child stays reviewed in the parent.
#[tokio::test(flavor = "multi_thread")]
async fn the_review_of_a_squashed_commit_shows_in_the_commit_that_it_went_into() {
    let mut repo = parent_and_child();
    let mut app = TestApp::launch(repo.root()).await;
    review_the_child(&mut app).await;

    repo.squash(&[&repo.find("child")], &repo.find("parent"));
    app.wait_until(|screen| !screen.contains("child")).await;
    let parent = repo.find("parent").change_id().to_string();
    app.keys(["sc"]).await;
    let screen = app.wait_until(|screen| screen.contains("c.rs:1  open")).await;
    let row = app
        .screen()
        .pane("Comments")
        .rows
        .into_iter()
        .exactly_one()
        .expect("the list has the comment");
    assert!(row.starts_with(&parent[..4]), "{screen}");
    let parent_row = stack_row(&screen, "parent").expect("the stack shows the parent");
    assert!(parent_row.trim_start().starts_with("1/3 "), "{screen}");
}

/// The rewrites that a worker found for an older stack, which arrive after those of the stack that the app shows,
/// change nothing: the review of a squashed commit stays in the commit that it went into.
#[tokio::test(flavor = "multi_thread")]
async fn the_rewrites_found_for_an_older_stack_change_nothing() {
    let mut repo = parent_and_child();
    let mut app = TestApp::launch(repo.root()).await;
    review_the_child(&mut app).await;
    repo.squash(&[&repo.find("child")], &repo.find("parent"));
    app.wait_until(|screen| !screen.contains("child")).await;
    app.settle().await;

    // The app's first stack is newer than any stack of the generation 0, and the worker found no rewrites for it.
    app.handle(Event::RewritesFound {
        generation: 0,
        result: Ok(Vec::new()),
    });
    app.settle().await;

    let screen = app.screen();
    let parent_row = stack_row(&screen, "parent").expect("the stack shows the parent");
    assert!(parent_row.trim_start().starts_with("1/3 "), "{screen}");
}

/// Each copy of a divergent change keeps the comments written on it, and the unreviewed list shows the description and
/// the hunks of each copy, although both copies have the same change ID.
#[tokio::test(flavor = "multi_thread")]
async fn the_copies_of_a_divergent_change_keep_their_comments_and_their_unreviewed_rows() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("base.txt", Some("base\n"))]);
    repo.set_trunk(&trunk);
    let older = repo.commit(&[&trunk], "X: add x", &[("x.txt", Some("x\n"))]);
    let newer = repo.diverge(&older, &[("w.txt", Some("w\n"))]);
    let newer = repo.describe(&newer, "X: add w");
    let newer = repo.rebase(&newer, &older);
    let working_copy = repo.commit(&[&newer], "Y: add y", &[("y.txt", Some("y\n"))]);
    repo.edit(&working_copy);
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(160, 30);

    // The newer copy, and then its description, which both copies have.
    app.keys(["j"]).await;
    write_comment(&mut app, "On the commit.").await;
    app.keys(["ll"]).await;
    write_comment(&mut app, "On the description.").await;
    assert!(app.screen().contains("┃ On the description."), "{}", app.screen());
    app.keys(["hh"]).await;

    let screen = app.screen();
    let rows = screen.pane("Stack").rows;
    let newer_row = rows.iter().position(|row| row.contains("X: add w"));
    assert!(
        newer_row.is_some_and(|row| rows[row + 1].contains("┃ On the commit.")),
        "{screen}"
    );
    // A snapshot of the working copy keeps the newer copy selected.
    repo.write("z.txt", "z\n");
    app.wait_until(|screen| {
        screen
            .pane("Stack")
            .rows
            .iter()
            .any(|row| row.contains("Y: add y") && row.trim_start().starts_with("0/3┊"))
    })
    .await;
    let screen = app.screen();
    assert!(
        screen.pane("Files").rows.iter().any(|row| row.contains("w.txt")),
        "{screen}"
    );
    // The older copy shows neither comment.
    app.keys(["j"]).await;
    let screen = app.screen();
    assert!(
        screen.pane("Files").rows.iter().any(|row| row.contains("x.txt")),
        "{screen}"
    );
    assert!(!screen.contains("On the description."), "{screen}");
    app.keys(["su"]).await;
    let rows = app.screen().pane("Unreviewed").rows;
    assert_eq!(
        rows.iter().filter(|shown| shown.contains("description")).count(),
        3,
        "{}",
        app.screen()
    );
    for file in ["w.txt", "x.txt"] {
        assert!(
            rows.iter().any(|shown| shown.contains(file)),
            "{file}:\n{}",
            app.screen()
        );
    }
}

/// A parent with a child that changes another file, and a working-copy commit on the child, so that a squash of the
/// child into the parent leaves the working-copy commit where it is.
fn parent_and_child() -> TestRepo {
    TestRepo::build_once(|| {
        let mut repo = TestRepo::init();
        let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
        repo.set_trunk(&trunk);
        let parent = repo.commit(&[&trunk], "parent", &[("p.rs", Some("fn p() {}\n"))]);
        let child = repo.commit(&[&parent], "child", &[("c.rs", Some("fn c() {}\n"))]);
        let working_copy = repo.commit(&[&child], "working copy", &[]);
        repo.edit(&working_copy);

        repo
    })
}

/// Writes a comment on the hunk of the child of `parent_and_child`, and marks it as reviewed.
async fn review_the_child(app: &mut TestApp) {
    app.resize(160, 40);
    app.keys(["jljl"]).await;
    write_comment(app, "On the child.").await;
    assert!(app.screen().contains("┃ On the child."), "{}", app.screen());
    app.keys(["rH"]).await;
    let screen = app.screen();
    let child = stack_row(&screen, "child").expect("the stack shows the child");
    assert!(child.trim_start().starts_with("1/2 "), "{screen}");
}

/// jj can undo a squash or an abandon, so the review of a commit that went into another commit or away comes back
/// with the commit as it was.
#[rstest]
#[case::squash(true)]
#[case::abandon(false)]
#[tokio::test(flavor = "multi_thread")]
async fn jj_undo_brings_back_the_review_of_a_squashed_or_abandoned_commit(#[case] squash: bool) {
    let mut repo = parent_and_child();
    let mut app = TestApp::launch(repo.root()).await;
    review_the_child(&mut app).await;
    app.keys(["sc"]).await;
    let before = (app.screen().to_string(), app.screen().pane("Comments").rows);
    app.key(KeyCode::Esc).await;

    let child = repo.find("child");
    if squash {
        repo.squash(&[&child], &repo.find("parent"));
    } else {
        repo.abandon(&child);
    }
    app.wait_until(|screen| !screen.contains("child")).await;
    repo.undo();
    app.wait_until(|screen| screen.contains("child")).await;
    app.keys(["sc"]).await;
    app.settle().await;

    let child = stack_row(&app.screen(), "child").expect("the stack shows the child");
    assert!(child.trim_start().starts_with("1/2 "), "{}", app.screen());
    assert_eq!(
        app.screen().pane("Comments").rows,
        before.1,
        "{}\nbefore:\n{}",
        app.screen(),
        before.0
    );
}

/// Whether the files pane shows `progress` on the row of the file `path`.
fn file_progress_is(screen: &Screen, path: &str, progress: &str) -> bool {
    screen.pane("Files").rows.iter().any(|row| {
        row.split_once('┊')
            .is_some_and(|(count, label)| count.trim() == progress && label.trim() == path)
    })
}

/// A fold of a series that the user reviewed whole stays reviewed, whether one squash moves the second and the third
/// commit into the first, or one squash after the other does, although the fold combines the hunks of `lib.rs` and
/// `a.rs` into hunks that the user never saw.
#[rstest]
#[case::in_one_squash(true)]
#[case::one_squash_after_the_other(false)]
#[tokio::test(flavor = "multi_thread")]
async fn a_fold_of_reviewed_commits_stays_reviewed(#[case] in_one_squash: bool) {
    let mut repo = series();
    let mut app = TestApp::launch(repo.root()).await;
    review_the_series(&mut app).await;

    let first = repo.find("first");
    if in_one_squash {
        repo.squash(&[&repo.find("second"), &repo.find("third")], &first);
    } else {
        let first = repo.squash(&[&repo.find("second")], &first);
        repo.squash(&[&repo.find("third")], &first);
    }
    app.wait_until(|screen| !screen.contains("third")).await;
    app.keys(["j"]).await;
    let screen = app.screen();

    assert!(screen.pane("Stack").header.contains(" 5/5 "), "{screen}");
    let first = stack_row(&screen, "first").expect("the stack shows the first commit");
    assert!(first.trim_start().starts_with("4/4 "), "{screen}");
    assert!(file_progress_is(&screen, "lib.rs", "2/2"), "{screen}");
    assert!(file_progress_is(&screen, "a.rs", "1/1"), "{screen}");
    assert!(!screen.contains("changed since your review"), "{screen}");
}

/// A fold of a series that the user reviewed in an earlier run stays reviewed, although this run never diffed the
/// commits that the fold combines, so the workers diff them for it.
#[tokio::test(flavor = "multi_thread")]
async fn a_fold_of_commits_reviewed_in_an_earlier_run_stays_reviewed() {
    let mut repo = series();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    review_the_series(&mut app).await;
    app.close().await;

    repo.squash(&[&repo.find("second"), &repo.find("third")], &repo.find("first"));
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    app.resize(160, 40);
    app.keys(["j"]).await;
    let screen = app.screen();

    let first = stack_row(&screen, "first").expect("the stack shows the first commit");
    assert!(first.trim_start().starts_with("4/4 "), "{screen}");
    assert!(file_progress_is(&screen, "lib.rs", "2/2"), "{screen}");
    assert!(file_progress_is(&screen, "a.rs", "1/1"), "{screen}");
}

/// A fold of a series with a hunk that the user left unreviewed leaves the file of the hunk unreviewed, and the other
/// files reviewed. `jj undo` of the fold brings back each commit of the series with the review that it had, because
/// the fold's reviewed files are derived, rather than written as marks.
#[tokio::test(flavor = "multi_thread")]
async fn a_fold_leaves_a_file_with_an_unreviewed_step_unreviewed_until_jj_undo() {
    let mut repo = series();
    let mut app = TestApp::launch(repo.root()).await;
    review_the_series(&mut app).await;
    // From the third commit to the hunk of `a.rs`, which `r` unmarks.
    app.keys(["ljlr"]).await;
    let screen = app.screen();
    assert!(screen.pane("Diff").header.ends_with(" a.rs"), "{screen}");
    assert!(screen.pane("Stack").header.contains(" 9/10 "), "{screen}");
    app.keys(["H"]).await;

    repo.squash(&[&repo.find("second"), &repo.find("third")], &repo.find("first"));
    app.wait_until(|screen| !screen.contains("third")).await;
    app.keys(["j"]).await;
    let screen = app.screen();
    let first = stack_row(&screen, "first").expect("the stack shows the first commit");
    assert!(first.trim_start().starts_with("3/4 "), "{screen}");
    assert!(file_progress_is(&screen, "lib.rs", "2/2"), "{screen}");
    assert!(file_progress_is(&screen, "a.rs", "0/1"), "{screen}");

    repo.undo();
    let screen = app.wait_until(|screen| screen.contains("third")).await;
    for (description, progress) in [("first", "3/3"), ("second", "3/3"), ("third", "2/3")] {
        let row = stack_row(&screen, description).expect("the stack shows the commit");
        assert!(row.starts_with(&format!("{progress} ")), "{screen}");
    }
}

/// A squash that moves the third commit into the first, past the second, which changes the same files, makes changes
/// to `lib.rs` and `a.rs` that don't line up into a chain of reviewed steps. The hunks of `lib.rs` stay reviewed as
/// before, because the fold keeps them as they were, but the hunk of `a.rs` that the fold combined is unreviewed.
#[tokio::test(flavor = "multi_thread")]
async fn a_fold_whose_steps_dont_line_up_leaves_their_combined_file_unreviewed() {
    let mut repo = series();
    let mut app = TestApp::launch(repo.root()).await;
    review_the_series(&mut app).await;

    repo.squash(&[&repo.find("third")], &repo.find("first"));
    app.wait_until(|screen| !screen.contains("third")).await;
    app.keys(["jj"]).await;
    let screen = app.screen();

    let first = stack_row(&screen, "first").expect("the stack shows the first commit");
    assert!(first.trim_start().starts_with("3/4 "), "{screen}");
    assert!(file_progress_is(&screen, "lib.rs", "2/2"), "{screen}");
    assert!(file_progress_is(&screen, "a.rs", "0/1"), "{screen}");
}

/// `r` on a hunk that the fold keeps reviewed unmarks it, and only it: the other hunk of its file stays reviewed. `u`
/// makes the hunk reviewed again.
#[tokio::test(flavor = "multi_thread")]
async fn unmarking_a_hunk_that_a_fold_keeps_reviewed_unmarks_only_it() {
    let mut repo = series();
    let mut app = TestApp::launch(repo.root()).await;
    review_the_series(&mut app).await;
    repo.squash(&[&repo.find("second"), &repo.find("third")], &repo.find("first"));
    app.wait_until(|screen| !screen.contains("third")).await;

    // From the first commit to the first hunk of `lib.rs`, past its description and `a.rs`.
    app.keys(["jljjlr"]).await;
    let screen = app.screen();
    assert!(screen.pane("Diff").header.ends_with(" lib.rs"), "{screen}");
    assert!(screen.pane("Stack").header.contains(" 4/5 "), "{screen}");
    assert!(file_progress_is(&screen, "lib.rs", "1/2"), "{screen}");
    assert!(file_progress_is(&screen, "a.rs", "1/1"), "{screen}");

    app.keys(["u"]).await;
    let screen = app.screen();
    assert!(screen.pane("Stack").header.contains(" 5/5 "), "{screen}");
}

/// When the working-copy commit moves to another branch and back, the selection and the comments list stay on a commit
/// that both branches have, as a start restores them: by the change and the item that they were on.
#[tokio::test(flavor = "multi_thread")]
async fn a_move_to_another_branch_keeps_the_selection_and_the_list_place_on_a_shared_commit() {
    let mut repo = branches_on_alpha();
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(160, 40);
    // A comment on each commit, and the comments list and with it the selection on that of `alpha`.
    for commit in 0..3 {
        if commit > 0 {
            app.keys(["j"]).await;
        }
        write_comment(&mut app, &format!("On commit {commit}.")).await;
    }
    app.keys(["sc"]).await;
    app.keys(["jj"]).await;
    assert_eq!(
        app.screen().pane("Comments").header,
        "Comments · 3/3",
        "{}",
        app.screen()
    );
    app.key(KeyCode::Enter).await;
    let selected = focus_path(&mut app);
    let alpha = &repo.find("alpha").change_id().to_string()[..4];
    assert!(selected.starts_with(alpha), "{}", app.screen());

    // The list's place is on the comment of `alpha`, the last of three and the only one on the other branch.
    for (branch, place) in [("echo", "1/1"), ("charlie", "3/3")] {
        repo.edit(&repo.find(branch));
        app.wait_until(|screen| stack_row(screen, branch).is_some_and(|row| row.contains('@')))
            .await;
        app.settle().await;
        assert_eq!(focus_path(&mut app), selected, "{}", app.screen());
        app.keys(["sc"]).await;
        assert_eq!(
            app.screen().pane("Comments").header,
            format!("Comments · {place}"),
            "{}",
            app.screen()
        );
        app.key(KeyCode::Esc).await;
    }
}
