use std::assert_matches;

use itertools::Itertools as _;
use jujuba_keymap::ListKind;
use jujuba_model::{LineNumber, RepoPath};
use jujuba_repo_fixture::TestRepo;
use jujuba_review::{CommentTarget, Progress};
use rstest::rstest;
use tempfile::TempDir;

use super::{TestApp, support::*};
use crate::{
    Event,
    app::{Info, ListItem, Notice, PathStep, ReviewTarget, lists::HunkRef},
    content::ShapeBody,
    view::panes::{DiffItem, PaneModel},
};

#[tokio::test(flavor = "multi_thread")]
async fn the_agent_writes_a_file_and_the_unchanged_hunks_stay_reviewed() {
    let repo = two_hunks();
    let mut app = TestApp::launch(repo.root()).await;

    app.keys([
        // Move from the commit to the first hunk of `f` and mark it reviewed.
        "l", "j", "l", "r",
    ])
    .await;
    assert_eq!(app.review_progress(), Progress::known(1, 3));

    repo.write("f", &lines(&[(2, "two"), (18, "EIGHTEEN")]));
    app.wait_until_state(|app| app.diff_rows().iter().any(|line| line.text == "EIGHTEEN"))
        .await;

    let commit = app.shown_commit().expect("a commit is shown");
    let file = app.shown_file("f").expect("f is shown");
    let ShapeBody::Text(shape) = &file.diff.shape().expect("f is diffed").body else {
        panic!("expected text diff for f");
    };
    let hunks = shape
        .hunks
        .iter()
        .map(|hunk| {
            (
                hunk.old_start,
                app.state().is_hunk_reviewed(&commit.change, &file.path, hunk.id),
            )
        })
        .collect_vec();
    assert_eq!(hunks, [(LineNumber::new(1), true), (LineNumber::new(15), false)]);
    assert_eq!(app.review_progress(), Progress::known(1, 3));
}

/// When the working-copy commit moves to another branch, the review of the commits that both branches have stays,
/// and that of the commits of the first branch leaves with them and comes back with them.
#[tokio::test(flavor = "multi_thread")]
async fn the_review_of_a_branch_leaves_and_comes_back_with_its_commits() {
    let mut repo = branches_on_alpha();
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(160, 40);
    // Write a comment on each commit and mark its file reviewed.
    for commit in 0..3 {
        app.keys([
            "H",
            "zg",
            "<esc>",
            &"j".repeat(commit),
            "cc",
            "On the commit.",
            "<enter>",
            "l",
            "j",
            "r",
        ])
        .await;
    }

    // Leave the list panel showing the comments list.
    app.keys(["sc", "<esc>"]).await;
    assert_eq!(app.commit_progress("alpha"), Some(Progress::known(1, 2)));
    assert_eq!(app.comments().count(), 3);

    repo.edit(&repo.find("echo"));
    app.wait_until_state(|app| app.commit_progress("echo").is_some() && app.commit_progress("charlie").is_none())
        .await;
    assert_eq!(app.commit_progress("alpha"), Some(Progress::known(1, 2)));
    assert_eq!(app.comments().count(), 1);

    repo.edit(&repo.find("charlie"));
    app.wait_until_state(|app| {
        app.commit_progress("bravo") == Some(Progress::known(1, 2))
            && app.commit_progress("charlie") == Some(Progress::known(1, 2))
    })
    .await;
    assert_eq!(app.commit_progress("alpha"), Some(Progress::known(1, 2)));
    assert_eq!(app.comments().count(), 3);
}

/// A trunk with `alpha` on it, and two branches on `alpha`: `bravo` and `charlie`, with the working-copy commit on
/// `charlie`, and `delta` and `echo`. Each commit adds a Rust file named after it.
fn branches_on_alpha() -> TestRepo {
    TestRepo::build_once(|| {
        let mut repo = TestRepo::init();
        let trunk = repo.commit(&[], "trunk", &[]);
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

/// A comment on a commit that the agent squashes into its parent shows on the parent, and the hunk that the user
/// reviewed in the child stays reviewed in the parent.
#[tokio::test(flavor = "multi_thread")]
async fn the_review_of_a_squashed_commit_shows_in_the_commit_that_it_went_into() {
    let mut repo = parent_and_child();
    let mut app = TestApp::launch(repo.root()).await;
    review_the_child(&mut app).await;

    repo.squash(&[&repo.find("child")], &repo.find("parent"));
    app.wait_until_state(|app| app.commit_progress("child").is_none()).await;
    let parent = repo.find("parent").change_id();
    app.wait_until_state(|app| {
        app.comments().any(|model| {
            model.comment.commits.is_one()
                && model.comment.commits.newest() == &parent
                && !model.comment.yanked
                && !model.is_outdated()
                && matches!(
                    model.comment.targets.first(),
                    CommentTarget::Text { path, anchor, .. }
                        if path.as_ref() == "c.rs" && anchor.range().start.line == LineNumber::new(1)
                )
        })
    })
    .await;
    assert_eq!(app.comments().count(), 1);
    assert_eq!(app.commit_progress("parent"), Some(Progress::known(1, 3)));
}

/// The rewrites that a worker found for an older stack, which arrive after those of the stack that the app shows,
/// change nothing: the review of a squashed commit stays in the commit that it went into.
#[tokio::test(flavor = "multi_thread")]
async fn the_rewrites_found_for_an_older_stack_change_nothing() {
    let mut repo = parent_and_child();
    let mut app = TestApp::launch(repo.root()).await;
    review_the_child(&mut app).await;
    repo.squash(&[&repo.find("child")], &repo.find("parent"));
    app.wait_until_state(|app| app.commit_progress("child").is_none()).await;
    app.settle().await;

    // The app's first stack is newer than any stack of the generation 0, and the worker found no rewrites for it.
    app.handle(Event::RewritesFound {
        generation: 0,
        result: Ok(Vec::new()),
    });
    app.settle().await;

    assert_eq!(app.commit_progress("parent"), Some(Progress::known(1, 3)));
}

/// Each copy of a divergent change keeps the comments written on it, and the unreviewed list shows the description and
/// the hunks of each copy, although both copies have the same change ID.
#[tokio::test(flavor = "multi_thread")]
async fn the_copies_of_a_divergent_change_keep_their_comments_and_their_unreviewed_rows() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[("base.txt", Some("base\n"))]);
    repo.set_trunk(&trunk);
    let older = repo.commit(&[&trunk], "X: add x", &[("x.txt", Some("x\n"))]);
    let newer = repo.diverge(&older, &[("w.txt", Some("w\n"))]);
    let newer = repo.describe(&newer, "X: add w");
    let newer = repo.rebase(&newer, &older);
    let working_copy = repo.commit(&[&newer], "Y: add y", &[("y.txt", Some("y\n"))]);
    repo.edit(&working_copy);
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(160, 30);

    // Comment on the newer copy and then on its description, which both copies have.
    app.keys([
        "k",
        "cc",
        "On the commit.",
        "<enter>",
        "ll",
        "cc",
        "On the description.",
        "<enter>",
    ])
    .await;
    assert!(app.shown_comment_under("On the description.").is_some());
    app.keys(["hh"]).await;

    assert_eq!(app.stack_pane_comment_commit("On the commit."), Some("X: add w"));

    // A snapshot of the working copy keeps the newer copy selected.
    repo.write("z.txt", "z\n");
    app.wait_until_state(|app| app.commit_progress("Y: add y") == Some(Progress::known(0, 3)))
        .await;
    assert!(app.shown_file("w.txt").is_some());

    // The older copy shows neither comment.
    app.keys(["j"]).await;
    assert!(app.shown_file("x.txt").is_some());
    assert!(app.shown_comment_under("On the description.").is_none());

    app.keys(["sr"]).await;
    let items = app.list().items.iter().collect_vec();
    let descriptions = items
        .iter()
        .filter(|item| {
            matches!(
                item,
                ListItem::Unreviewed {
                    target: ReviewTarget::Description(_),
                    ..
                }
            )
        })
        .count();
    assert_eq!(descriptions, 3, "{items:?}");

    for file in ["w.txt", "x.txt"] {
        assert!(
            items.iter().any(|item| matches!(
                item,
                ListItem::Unreviewed {
                    target: ReviewTarget::Hunk(HunkRef { path, .. }),
                    ..
                } if path.as_ref() == file
            )),
            "{file}: {items:?}"
        );
    }
}

/// A parent with a child that changes another file, and a working-copy commit on the child, so that a squash of the
/// child into the parent leaves the working-copy commit where it is.
fn parent_and_child() -> TestRepo {
    TestRepo::build_once(|| {
        let mut repo = TestRepo::init();
        let trunk = repo.commit(&[], "trunk", &[]);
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
    app.keys([
        // Move up from `parent` to `child`, enter its file list, select `c.rs`, and enter its hunk.
        "k", "l", "j", "l",
    ])
    .await;
    app.keys(["cc", "On the child.", "<enter>"]).await;
    assert_matches!(
        app.comments().exactly_one().ok(),
        Some(model) if model.comment.body.as_ref() == "On the child."
    );
    app.keys([
        // Mark the hunk reviewed and return to the stack pane.
        "r", "H",
    ])
    .await;
    assert_eq!(app.commit_progress("child"), Some(Progress::known(1, 2)));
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
    let snapshot = |app: &TestApp| {
        app.comments()
            .map(|model| (model.comment.clone(), model.outdated_count))
            .collect_vec()
    };
    let before = snapshot(&app);

    let child = repo.find("child");

    if squash {
        repo.squash(&[&child], &repo.find("parent"));
    } else {
        repo.abandon(&child);
    }

    app.wait_until_state(|app| app.commit_progress("child").is_none()).await;
    repo.undo();
    app.wait_until_state(|app| app.commit_progress("child").is_some()).await;

    assert_eq!(app.commit_progress("child"), Some(Progress::known(1, 2)));
    assert_eq!(snapshot(&app), before);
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
    app.keys(["rrrr"]).await;
    assert_eq!(app.review_progress(), Progress::known(10, 10));

    let first = repo.find("first");

    if in_one_squash {
        repo.squash(&[&repo.find("second"), &repo.find("third")], &first);
    } else {
        let first = repo.squash(&[&repo.find("second")], &first);
        repo.squash(&[&repo.find("third")], &first);
    }

    app.wait_until_state(|app| app.commit_progress("third").is_none()).await;
    app.keys(["j"]).await;

    assert_eq!(app.review_progress(), Progress::known(5, 5));
    assert_eq!(app.commit_progress("first"), Some(Progress::known(4, 4)));
    assert_eq!(app.file_progress("lib.rs"), Some(Progress::known(2, 2)));
    assert_eq!(app.file_progress("a.rs"), Some(Progress::known(1, 1)));
    assert!(!matches!(app.notice(), Some(Notice::Info(Info::Unreviewed(_)))));
}

/// A fold of a series that the user reviewed in an earlier run stays reviewed, although this run never diffed the
/// commits that the fold combines, so the workers diff them for it.
#[tokio::test(flavor = "multi_thread")]
async fn a_fold_of_commits_reviewed_in_an_earlier_run_stays_reviewed() {
    let mut repo = series();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    app.keys(["rrrr"]).await;
    assert_eq!(app.review_progress(), Progress::known(10, 10));
    app.close().await;

    repo.squash(&[&repo.find("second"), &repo.find("third")], &repo.find("first"));
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    app.resize(160, 40);
    app.keys(["j"]).await;

    assert_eq!(app.commit_progress("first"), Some(Progress::known(4, 4)));
    assert_eq!(app.file_progress("lib.rs"), Some(Progress::known(2, 2)));
    assert_eq!(app.file_progress("a.rs"), Some(Progress::known(1, 1)));
}

/// A fold of a series with a hunk that the user left unreviewed leaves the file of the hunk unreviewed, and the other
/// files reviewed. `jj undo` of the fold brings back each commit of the series with the review that it had, because
/// the fold's reviewed files are derived, rather than written as marks.
#[tokio::test(flavor = "multi_thread")]
async fn a_fold_leaves_a_file_with_an_unreviewed_step_unreviewed_until_jj_undo() {
    let mut repo = series();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["rrrr"]).await;
    assert_eq!(app.review_progress(), Progress::known(10, 10));
    app.keys([
        // Move from the working-copy commit to the third commit, to the hunk of `a.rs`, and unmark it.
        "j", "l", "j", "l", "r",
    ])
    .await;
    assert_eq!(
        app.head_path().steps,
        [
            PathStep::File(RepoPath::new("a.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );
    assert_eq!(app.review_progress(), Progress::known(9, 10));
    app.keys(["H"]).await;

    repo.squash(&[&repo.find("second"), &repo.find("third")], &repo.find("first"));
    app.wait_until_state(|app| app.commit_progress("third").is_none()).await;
    app.keys(["j"]).await;
    assert_eq!(app.commit_progress("first"), Some(Progress::known(3, 4)));
    assert_eq!(app.file_progress("lib.rs"), Some(Progress::known(2, 2)));
    assert_eq!(app.file_progress("a.rs"), Some(Progress::known(0, 1)));

    repo.undo();
    app.wait_until_state(|app| app.commit_progress("third").is_some()).await;

    for (description, progress) in [
        ("first", Progress::known(3, 3)),
        ("second", Progress::known(3, 3)),
        ("third", Progress::known(2, 3)),
    ] {
        assert_eq!(app.commit_progress(description), Some(progress), "{description}");
    }
}

/// A squash that moves the third commit into the first, past the second, which changes the same files, makes changes
/// to `lib.rs` and `a.rs` that don't line up into a chain of reviewed steps. The hunks of `lib.rs` stay reviewed as
/// before, because the fold keeps them as they were, but the hunk of `a.rs` that the fold combined is unreviewed.
#[tokio::test(flavor = "multi_thread")]
async fn a_fold_whose_steps_dont_line_up_leaves_their_combined_file_unreviewed() {
    let mut repo = series();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["rrrr"]).await;
    assert_eq!(app.review_progress(), Progress::known(10, 10));

    repo.squash(&[&repo.find("third")], &repo.find("first"));
    app.wait_until_state(|app| app.commit_progress("third").is_none()).await;
    app.keys(["jj"]).await;

    assert_eq!(app.commit_progress("first"), Some(Progress::known(3, 4)));
    assert_eq!(app.file_progress("lib.rs"), Some(Progress::known(2, 2)));
    assert_eq!(app.file_progress("a.rs"), Some(Progress::known(0, 1)));
}

/// `r` on a hunk that the fold keeps reviewed unmarks it, and only it: the other hunk of its file stays reviewed. `u`
/// makes the hunk reviewed again.
#[tokio::test(flavor = "multi_thread")]
async fn unmarking_a_hunk_that_a_fold_keeps_reviewed_unmarks_only_it() {
    let mut repo = series();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["rrrr"]).await;
    assert_eq!(app.review_progress(), Progress::known(10, 10));
    repo.squash(&[&repo.find("second"), &repo.find("third")], &repo.find("first"));
    app.wait_until_state(|app| app.commit_progress("third").is_none()).await;

    app.keys([
        // Move from the first commit past its description and `a.rs` to the first hunk of `lib.rs`, and unmark it.
        "j", "l", "jj", "l", "r",
    ])
    .await;
    assert_eq!(
        app.head_path().steps,
        [
            PathStep::File(RepoPath::new("lib.rs")),
            PathStep::Hunk { index: 0, count: 2 },
        ]
    );
    assert_eq!(app.review_progress(), Progress::known(4, 5));
    assert_eq!(app.file_progress("lib.rs"), Some(Progress::known(1, 2)));
    assert_eq!(app.file_progress("a.rs"), Some(Progress::known(1, 1)));

    app.keys(["u"]).await;
    assert_eq!(app.review_progress(), Progress::known(5, 5));
}

/// When the working-copy commit moves to another branch and back, the selection and the comments list stay on a commit
/// that both branches have, by the change and the item that they were on.
#[tokio::test(flavor = "multi_thread")]
async fn a_move_to_another_branch_keeps_the_selection_and_the_list_place_on_a_shared_commit() {
    let mut repo = branches_on_alpha();
    let alpha = repo.find("alpha").change_id();
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(160, 40);
    // Write a comment on each commit, and yank `alpha`'s so it sits at the end of the list after the open comments of
    // `bravo` and `charlie`, giving it a different index on each branch.
    for commit in 0..3 {
        if commit > 0 {
            app.keys(["j"]).await;
        }

        app.keys(["cc", &format!("On commit {commit}."), "<enter>"]).await;
        if commit == 0 {
            app.keys(["cy"]).await;
        }
    }

    app.keys([
        // Open the comments list and move to the comment of `alpha`.
        "sc", "jj",
    ])
    .await;
    let list = app.list();
    assert_eq!(
        (list.kind, list.head, list.items.len()),
        (ListKind::Comments, Some(2), 3)
    );
    app.keys(["<enter>"]).await;
    assert_eq!(app.head_path().commit.as_ref().map(|commit| &commit.id), Some(&alpha));

    // The list's place is on the comment of `alpha`, the last of three and the only one on the other branch.
    for (branch, expected_head, expected_len) in [("echo", Some(0), 1), ("charlie", Some(2), 3)] {
        repo.edit(&repo.find(branch));
        app.wait_until_state(|app| {
            app.state()
                .commits()
                .iter()
                .any(|commit| commit.title() == branch && commit.details.is_working_copy)
        })
        .await;
        app.settle().await;
        assert_eq!(app.head_path().commit.as_ref().map(|commit| &commit.id), Some(&alpha));
        app.keys(["sc"]).await;
        let list = app.list();
        assert_eq!(
            (list.kind, list.head, list.items.len()),
            (ListKind::Comments, expected_head, expected_len)
        );
        app.keys(["<esc>"]).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn selected_divergent_copies_show_both_files() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[("base.txt", Some("base\n"))]);
    repo.set_trunk(&trunk);
    let older = repo.commit(&[&trunk], "X: add x", &[("x.txt", Some("x\n"))]);
    let newer = repo.diverge(&older, &[("w.txt", Some("w\n"))]);
    let newer = repo.describe(&newer, "X: add w");
    let newer = repo.rebase(&newer, &older);
    let working_copy = repo.commit(&[&newer], "Y: add y", &[("y.txt", Some("y\n"))]);
    repo.edit(&working_copy);
    let mut app = TestApp::launch(repo.root()).await;
    app.resize(160, 30);

    app.keys(["vk"]).await;
    let commit = app.shown_commit().expect("combined commit is shown");
    assert_eq!(commit.changes().len(), 2);
    let paths = commit.files().iter().map(|file| file.path.as_ref()).collect_vec();
    assert_eq!(paths, ["w.txt", "x.txt"]);

    app.keys(["<esc>lr"]).await;
    assert_eq!(app.commit_progress("X: add w"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("X: add x"), Some(Progress::known(0, 2)));
}

#[tokio::test(flavor = "multi_thread")]
async fn reviewing_divergent_copies_together_marks_both_descriptions() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[]);
    repo.set_trunk(&trunk);
    let older = repo.commit(&[&trunk], "first description", &[]);
    let newer = repo.diverge(&older, &[("new", Some("line\n"))]);
    let newer = repo.describe(&newer, "second description");
    let newer = repo.rebase(&newer, &older);
    repo.edit(&newer);

    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["vkr"]).await;

    assert_eq!(app.review_progress(), Progress::known(3, 3));
}

#[tokio::test(flavor = "multi_thread")]
async fn reordering_commits_keeps_comments_and_layout_on_their_commits() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[]);
    repo.set_trunk(&trunk);
    let old_b = (1..=20).map(|line| format!("{line}\n")).collect::<String>();
    let new_b = old_b.replace("2\n", "two\n").replace("19\n", "nineteen\n");
    let trunk = repo.commit(&[&trunk], "base", &[("b.rs", Some(&old_b))]);
    repo.set_trunk(&trunk);
    let first = repo.commit(&[&trunk], "first", &[("a.rs", Some("alpha\n"))]);
    let second = repo.commit(&[&first], "second", &[("b.rs", Some(&new_b))]);
    repo.edit(&second);

    let mut app = TestApp::launch(repo.root()).await;
    // Launch starts on `first` (`a.rs`); write a comment there, then move up to `second` (`b.rs`) and write one there.
    app.keys(["ljll", "cc", "On first.", "<enter>"]).await;
    app.keys(["Hkljll", "cc", "On second.", "<enter>"]).await;

    let visible_comments = |app: &TestApp| {
        app.diff_pane()
            .visible()
            .filter_map(|(_, line)| match line.item {
                DiffItem::Comment { comment, .. } => Some(comment.comment.body.as_ref().to_owned()),
                _ => None,
            })
            .collect_vec()
    };
    assert_eq!(visible_comments(&app), ["On second."]);

    // Swap commit order: rebase `second` onto `trunk`, then `first` onto `second`.
    let rebased_second = repo.rebase(&second, &trunk);
    let rebased_first = repo.rebase(&first, &rebased_second);
    repo.edit(&rebased_first);
    app.wait_until_state(|app| app.state().commits().first().map(|commit| commit.title()) == Some("first"))
        .await;
    app.settle().await;

    // Selection follows `second` (now bottom); return to stack and check both `second` and `first` (now top).
    app.keys(["H"]).await;
    assert!(app.diff_shows_file("b.rs"));
    assert_eq!(visible_comments(&app), ["On second."]);

    app.keys(["k"]).await;
    assert!(app.diff_shows_file("a.rs"));
    assert_eq!(visible_comments(&app), ["On first."]);
}
