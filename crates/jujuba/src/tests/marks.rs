use std::assert_matches;

use itertools::Itertools as _;
use model::{LineNumber, RepoPath, Side};
use repo_fixture::TestRepo;
use review::Progress;
use rstest::rstest;
use tempfile::TempDir;

use super::{TestApp, support::*};
use crate::{
    Emptied, HunkRef, Info, ListItem, Notice, Options, ReviewRange, ReviewTarget, Unavailability, Warning,
    models::{DiffItem, PaneModel, PathStep, StackLine},
};

#[tokio::test(flavor = "multi_thread")]
async fn r_marks_a_hunk_and_moves_to_the_next_unreviewed_one() {
    let repo = two_files();
    let mut app = TestApp::launch(repo.root()).await;

    // From the commit, `l` enters its description, `j` goes to the first file, and `l` enters its hunk.
    app.keys(["ljlr"]).await;

    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("b.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );
    // The files pane counts the file's reviewed hunks.
    assert_eq!(app.file_progress("a.rs"), Some(Progress::known(1, 1)));
    assert!(
        app.diff_pane().lines().all(|line| !matches!(
            line.item,
            DiffItem::HunkHeader {
                is_reviewed: Some(true),
                ..
            }
        )),
        "the shown hunk of b.rs is still unreviewed"
    );
    assert_eq!(app.review_progress(), Progress::known(1, 3));

    // `hkl` goes back to the reviewed hunk, and `r` unmarks it and stays on it.
    app.keys(["hklr"]).await;

    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("a.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );
    assert_eq!(app.review_progress(), Progress::known(0, 3));
}

/// `r` in the stack pane marks the selected commit and moves to the next one left to review, from the oldest to the
/// newest and then around to the oldest, and stays on a commit that it unmarks.
#[tokio::test(flavor = "multi_thread")]
async fn r_marks_a_commit_and_moves_to_the_next_unreviewed_one() {
    let (repo, _) = three_commits();
    let [oldest, middle, newest] = ["oldest", "middle", "newest"].map(|name| repo.find(name).change_id());
    let mut app = TestApp::launch(repo.root()).await;

    app.keys(["ze<esc>k"]).await;
    assert_eq!(app.selection().head.commit(), Some(&middle));
    app.keys(["r"]).await;
    assert_eq!(app.selection().head.commit(), Some(&newest));

    // From the oldest commit, `r` skips the reviewed middle one.
    app.keys(["ze<esc>r"]).await;
    assert_eq!(app.selection().head.commit(), Some(&newest));

    app.keys(["r"]).await;
    assert_matches!(app.notice(), Some(Notice::Info(Info::Emptied(Emptied::Review))));
    assert_eq!(app.selection().head.commit(), Some(&newest), "r stays on the last one");

    // `r` on a reviewed commit unmarks it and stays on it, which takes away the notice that nothing is left. Each
    // commit has a description and a file to review.
    app.keys(["r"]).await;
    assert_matches!(app.notice(), None);
    assert_eq!(app.review_progress(), Progress::known(4, 6));
    assert_eq!(app.selection().head.commit(), Some(&newest));
    app.keys(["ze<esc>r"]).await;
    assert_eq!(app.selection().head.commit(), Some(&oldest));
    assert_eq!(app.review_progress(), Progress::known(2, 6));

    // From the newest commit, `r` wraps around to the oldest one that is left to review.
    app.keys(["zg<esc>r"]).await;
    assert_eq!(app.selection().head.commit(), Some(&oldest));
}

/// `r` on the last files of a commit selects its description, which comes before them, rather than the next commit.
#[tokio::test(flavor = "multi_thread")]
async fn r_on_the_files_of_a_commit_selects_its_description_before_the_next_commit() {
    let repo = stack();
    let first = repo.find("first: add b").change_id();
    let mut app = TestApp::launch(repo.root()).await;
    // The file of the older commit, which the newer one follows in review order.
    app.keys(["ljr"]).await;

    let selection = app.selection();
    assert_eq!(selection.head.commit(), Some(&first));
    assert_eq!(selection.head.after_commit(), [PathStep::Description]);
    assert!(app.diff_pane().lines().any(|line| matches!(
        line.item,
        DiffItem::DescriptionLine {
            text: "first: add b",
            ..
        }
    )));
}

/// A commit without a description has a hunk with one line that says so, but nothing to review there: the
/// description's progress is `0/0`, complete, `r` on the commit doesn't mark it, `r` inside it moves to the next
/// unreviewed node without marking anything, and the commit's progress counts its files.
#[tokio::test(flavor = "multi_thread")]
async fn an_empty_description_has_a_hunk_with_one_line_that_counts_for_nothing() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(&[&trunk], "", &[("a.rs", Some("fn a() {}\n"))]);
    repo.edit(&commit);
    let mut app = TestApp::launch(repo.root()).await;

    // `r` on the commit marks its file and not its description.
    app.keys(["ru"]).await;
    assert_matches!(
        app.notice(),
        Some(Notice::Info(Info::Undid(summary))) if summary == "marking 1 hunk reviewed"
    );

    app.keys(["lll"]).await;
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

    // `r` on the empty description's hunk moves to the next unreviewed hunk without marking anything.
    app.keys(["hr"]).await;
    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("a.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );
    assert_eq!(app.review_progress(), Progress::known(0, 1));
    let items = app.list_panel().lines().map(|line| line.item).collect_vec();
    assert_matches!(
        &items[..],
        [ListItem::Unreviewed {
            target: ReviewTarget::Hunk(HunkRef { path, .. }),
            ..
        }] if path.as_ref() == "a.rs"
    );

    // On the description's line and on its row in the files pane, `r` moves to the next unreviewed node at that level.
    app.keys(["hkllr"]).await;
    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("a.rs")),
            PathStep::Hunk { index: 0, count: 1 },
            PathStep::Line {
                side: Side::New,
                number: LineNumber::new(1),
            },
        ]
    );
    app.keys(["hhkr"]).await;
    assert_eq!(
        app.selection().head.after_commit(),
        [PathStep::File(RepoPath::new("a.rs"))]
    );
    assert_eq!(app.review_progress(), Progress::known(0, 1));

    // When nothing else is left to review, `r` on the empty description says so without marking anything.
    app.keys(["rkr"]).await;
    assert_matches!(app.notice(), Some(Notice::Info(Info::Emptied(Emptied::Review))));
    assert_eq!(app.selection().head.after_commit(), [PathStep::Description]);
}

/// A new working copy, which is empty and has no description, has nothing to review: its progress is `0/0`, complete,
/// the unreviewed list doesn't list its description, and the stack's total doesn't count it, so the total is complete
/// once the rest of the stack is reviewed. Once the working copy has a description, that is to review.
#[tokio::test(flavor = "multi_thread")]
async fn an_empty_working_copy_has_nothing_to_review() {
    let mut repo = one_file("a.rs", "fn a() {}\n");
    let parent = repo.working_copy();
    let empty = repo.commit(&[&parent], "", &[]);
    repo.edit(&empty);
    let change = empty.change_id().clone();
    let mut app = TestApp::launch(repo.root()).await;
    assert!(app.stack_pane().lines().any(|line| {
        matches!(
            line,
            StackLine::Commit {
                change: label,
                is_working_copy: true,
                progress: Some(shown),
                ..
            } if *label.id == change && shown == Progress::known(0, 0)
        )
    }));
    let unreviewed = app.list_panel();
    assert!(!unreviewed.is_empty());
    assert!(unreviewed.lines().all(|line| {
        !matches!(
            line.item,
            ListItem::Unreviewed {
                target: ReviewTarget::Description(ref id),
                ..
            } | ListItem::Unreviewed {
                target: ReviewTarget::Hunk(HunkRef { change: ref id, .. }),
                ..
            } if *id == change
        )
    }));
    assert_eq!(app.review_progress(), Progress::known(0, 2));

    // `r` on the described commit reviews the whole stack.
    app.keys(["r"]).await;
    assert_eq!(app.review_progress(), Progress::known(2, 2));

    let described = repo.describe(&empty, "wip");
    repo.edit(&described);
    app.wait_until_state(|app| app.review_progress() == Progress::known(2, 3))
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn r_finishes_a_commit_before_moving_to_the_next_commit() {
    let repo = stack();
    let first = repo.find("first: add b").change_id();
    let second = repo.find("second: add c").change_id();
    let mut app = TestApp::launch(repo.root()).await;
    // The older commit, its folder `src/`, and the hunk of its file.
    app.keys(["ljl"]).await;
    let selection = app.selection();
    assert_eq!(selection.head.commit(), Some(&first));
    assert_eq!(
        selection.head.after_commit(),
        [
            PathStep::File(RepoPath::new("src/lib.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );

    app.keys(["r"]).await;
    let selection = app.selection();
    assert_eq!(selection.head.commit(), Some(&first));
    assert_eq!(
        selection.head.after_commit(),
        [PathStep::Description, PathStep::Hunk { index: 0, count: 1 }]
    );

    app.keys(["r"]).await;
    let selection = app.selection();
    assert_eq!(selection.head.commit(), Some(&second));
    assert_eq!(
        selection.head.after_commit(),
        [PathStep::Description, PathStep::Hunk { index: 0, count: 1 }]
    );

    app.keys(["r"]).await;
    let selection = app.selection();
    assert_eq!(selection.head.commit(), Some(&second));
    assert_eq!(
        selection.head.after_commit(),
        [
            PathStep::File(RepoPath::new("src/c.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );
}

/// After `r`, the files pane selects the next file that is left to review after the selection, and only then wraps
/// around to the files before it.
#[tokio::test(flavor = "multi_thread")]
async fn r_in_the_files_pane_goes_forward_before_it_wraps_around() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[]);
    repo.set_trunk(&trunk);
    let files = (1..=6)
        .map(|file| (format!("f{file}.rs"), format!("fn f{file}() {{}}\n")))
        .collect_vec();
    let changes = files
        .iter()
        .map(|(path, content)| (path.as_str(), Some(content.as_str())))
        .collect_vec();
    let commit = repo.commit(&[&trunk], "six files", &changes);
    repo.edit(&commit);
    let mut app = TestApp::launch(repo.root()).await;

    // The description, then the files 1 and 2, then file 4, which skips file 3.
    app.keys(["lrrrjr"]).await;
    assert_eq!(
        app.selection().head.after_commit(),
        [PathStep::File(RepoPath::new("f5.rs"))]
    );
    app.keys(["r"]).await;
    assert_eq!(
        app.selection().head.after_commit(),
        [PathStep::File(RepoPath::new("f6.rs"))]
    );
    app.keys(["r"]).await;
    assert_eq!(
        app.selection().head.after_commit(),
        [PathStep::File(RepoPath::new("f3.rs"))]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn undos_and_as_many_redos_leave_the_review_as_it_was() {
    let repo = two_files();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    // Yanks a comment on the line of `a.rs`, then marks its hunk and the hunk of `b.rs`.
    app.keys(["ljll"]).await;
    app.write_comment("Sent.").await;
    app.keys(["sccy<enter>hrr"]).await;
    // The review progress and the number of comments.
    let reviewed = |app: &TestApp| {
        (
            app.file_progress("a.rs"),
            app.file_progress("b.rs"),
            app.commit_progress("two files"),
            app.comments().count(),
        )
    };
    let before = reviewed(&app);
    assert_eq!(
        before,
        (
            Some(Progress::known(1, 1)),
            Some(Progress::known(1, 1)),
            Some(Progress::known(2, 3)),
            1,
        )
    );

    app.keys(["uuu"]).await;
    assert_eq!(app.comments().count(), 1);
    app.keys(["jkhlUUU"]).await;

    assert_eq!(reviewed(&app), before);
    app.keys(["U"]).await;
    assert_matches!(app.notice(), Some(Notice::Warning(Warning::NothingToRedo)));
    let app = app.restart(repo.root(), state_dir.path()).await;
    assert_eq!(reviewed(&app), before, "the store has the same review");
}

/// `r` on the last item that the pane or the list has left to review in the newest commit leaves the selection where it
/// is, in the pane or the list that has the focus. The pane cases mark the description first, which `r` would
/// otherwise wrap around to. In the unreviewed list, `rrr` marks the descriptions and all but the last hunk.
#[rstest]
#[case::at_the_hunk_level("klrl")]
#[case::at_the_entry_level("klr")]
#[case::in_the_unreviewed_list("srrrr")]
#[tokio::test(flavor = "multi_thread")]
async fn r_at_the_end_of_the_newest_commit_stays_there(#[case] keys: &str) {
    let repo = stack();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys([keys]).await;
    let before = app.selection();

    app.keys(["r"]).await;

    assert_matches!(app.notice(), Some(Notice::Info(Info::Emptied(Emptied::Review))));
    assert_eq!(app.selection(), before);
}

/// `r` marks the selection, so on a range without commits it warns that there is nothing to review.
#[tokio::test(flavor = "multi_thread")]
async fn r_on_a_range_without_commits_says_there_is_nothing_to_review() {
    let repo = stack();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_with(Options {
        review_range: ReviewRange::Range {
            base: Some("trunk()".into()),
            head: Some("trunk()".into()),
        },
        ..TestApp::options(repo.root(), state_dir.path())
    })
    .await;

    app.keys(["r"]).await;

    assert_matches!(app.notice(), Some(Notice::Warning(Warning::NothingToReview)));
}

/// `r` in the comments list toggles reviewed on what the selected comment is on without leaving the list.
#[tokio::test(flavor = "multi_thread")]
async fn r_in_the_comments_list_marks_the_commented_target() {
    let repo = two_files();
    let mut app = TestApp::launch(repo.root()).await;

    app.keys(["ljl"]).await;
    app.write_comment("Check a.rs.").await;
    app.keys(["sc", "r"]).await;

    assert_eq!(app.file_progress("a.rs"), Some(Progress::known(1, 1)));
    assert_eq!(app.comments().count(), 1);

    // Pressing `r` again unmarks the hunk while keeping the comments list open.
    app.keys(["r"]).await;
    assert_eq!(app.file_progress("a.rs"), Some(Progress::known(0, 1)));
    assert_eq!(app.comments().count(), 1);
}

/// `r` on a multi-commit text comment in the comments list (or a search over it) is blocked with a list-appropriate
/// warning (not suggesting `h`, which is blocked in lists), and `r` in a search over multi-commit files marks the
/// matched file across every commit in the range while a search over a multi-commit diff is blocked.
#[tokio::test(flavor = "multi_thread")]
async fn r_in_comments_and_search_lists_handles_multi_commit_targets() {
    let repo = stack();
    let mut app = TestApp::launch(repo.root()).await;

    // Write a comment on a line of the combined diff of both commits.
    app.keys(["%", "l", "l"]).await;
    app.write_comment("Combined diff note.").await;

    // In the comments list and a search over it, `r` is blocked with `MarkMultipleCommitsInList`.
    app.keys(["sc", "r"]).await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unavailable(
            Unavailability::MarkMultipleCommitsInList
        )))
    );
    app.keys(["/Combined<enter>", "r"]).await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unavailable(
            Unavailability::MarkMultipleCommitsInList
        )))
    );

    // A search over multi-commit files marks the matched file in its commits, while a search over multi-commit diff
    // blocks `r` with `MarkMultipleCommitsInList`.
    app.keys(["<enter>", "H", "%", "l", "/b.rs<enter>", "r"]).await;
    assert_eq!(app.commit_progress("first: add b"), Some(Progress::known(1, 2)));

    app.keys(["<enter>", "l", "/fn<enter>", "r"]).await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unavailable(
            Unavailability::MarkMultipleCommitsInList
        )))
    );
}

/// `r` in the comments list on a multi-commit file comment follows renames so older commits' earlier paths are marked
/// too, matching `r` in the combined files pane.
#[tokio::test(flavor = "multi_thread")]
async fn r_in_the_comments_list_follows_renames_on_multi_commit_file_comments() {
    let mut repo = TestRepo::init();
    let base = ten_lines("old");
    let first_body = base.replace("line 2 of old", "line 2, edited");
    let second_body = first_body.replace("line 8 of old", "line 8, renamed");
    let trunk = repo.commit(&[], "trunk", &[("old.rs", Some(&base))]);
    repo.set_trunk(&trunk);
    let first = repo.commit(&[&trunk], "first", &[("old.rs", Some(&first_body))]);
    let second = repo.commit(&[&first], "second", &[("old.rs", None), ("new.rs", Some(&second_body))]);
    repo.edit(&second);

    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["%", "l"]).await;
    app.write_comment("Check renamed file.").await;

    app.keys(["sc", "r"]).await;
    assert_eq!(app.commit_progress("first"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("second"), Some(Progress::known(1, 2)));
}
