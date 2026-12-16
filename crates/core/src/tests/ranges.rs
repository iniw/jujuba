use std::assert_matches;

use itertools::Itertools as _;
use jujuba_diff::RowKind;
use jujuba_model::RepoPath;
use jujuba_repo_fixture::TestRepo;
use jujuba_review::Progress;
use rstest::rstest;
use tempfile::TempDir;

use super::{TestApp, support::*};
use crate::{
    app::{Focused, Info, Notice, Pane, PathStep, notice::Emptied},
    commits::FileStatus,
    view::panes::{PaneModel, Shown},
};

/// A selection of several commits shows as one revision. The files pane lists only the files that the commits change
/// together, since each description belongs to its own commit. `l` goes into these entries, and `h` back to the
/// commits.
#[tokio::test(flavor = "multi_thread")]
async fn a_selection_of_several_commits_lists_the_files_that_they_change_together() {
    let repo = stack();
    let mut app = TestApp::launch(repo.root()).await;

    app.keys(["zg<esc>vj"]).await;

    let commit = app.shown_commit().expect("combined commit is shown");
    assert_eq!(commit.changes().len(), 2);
    assert!(commit.description().is_none());
    let paths = commit.files().iter().map(|file| file.path.as_ref()).collect_vec();
    assert_eq!(paths, ["src/c.rs", "src/lib.rs"]);
    assert_eq!(app.folder_progress("src"), Some(Progress::known(0, 2)));
    assert_eq!(app.file_progress("src/c.rs"), Some(Progress::known(0, 1)));
    assert_eq!(app.file_progress("src/lib.rs"), Some(Progress::known(0, 1)));
    // The files of the selection are those that the commits change together, from the trunk to the newest commit.
    let added = app
        .diff_rows()
        .into_iter()
        .filter(|line| matches!(line.kind, RowKind::Added { .. }))
        .map(|line| line.text)
        .collect_vec();
    assert!(
        added.contains(&"fn c() {}") && added.contains(&"fn b() {}"),
        "{added:?}"
    );

    app.keys(["l"]).await;
    assert_eq!(app.head_path().steps, [PathStep::File(RepoPath::new("src/c.rs"))]);
    app.keys(["h"]).await;
    assert_eq!(app.focused(), Focused::Pane(Pane::Stack));
    assert_ne!(app.diff_pane().header().shown, Shown::Nothing);
}

/// `%` in the stack pane, `%` in the files pane and `l` show the whole stack in the diff pane: the hunks of every file,
/// without the descriptions, which belong to their own commits, and `j` goes through them from one file to the next.
/// The keys wait for the files of the range when they come before the files load.
#[tokio::test(flavor = "multi_thread")]
async fn percent_in_the_stack_and_the_files_pane_then_l_reads_the_whole_stack() {
    let (repo, _) = three_commits();
    let mut app = TestApp::launch(repo.root()).await;

    app.keys(["%l%l"]).await;
    assert_eq!(app.files_pane().header().shown.map(|shown| shown.count), Some(3));
    assert!(["m", "n", "o"].iter().all(|file| app.diff_shows_file(file)));
    assert_eq!(app.diff_pane().header().shown, Shown::Files(3));
    assert!(!app.diff_shows_description());

    // The hunks of `m`, `n` and `o`.
    assert_eq!(
        app.head_path().steps,
        [
            PathStep::File(RepoPath::new("m")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );
    app.keys(["jj"]).await;
    assert_eq!(
        app.head_path().steps,
        [
            PathStep::File(RepoPath::new("o")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );
}

/// `r` on every file of a range of several commits marks the files in each commit and leaves the descriptions, which
/// the range doesn't show, to the commits, where `r` in the stack pane marks them with the rest of each commit.
#[tokio::test(flavor = "multi_thread")]
async fn r_on_the_files_of_a_range_leaves_the_descriptions_to_their_commits() {
    let (repo, _) = three_commits();
    let mut app = TestApp::launch(repo.root()).await;

    app.keys(["%l%r"]).await;
    assert_eq!(app.review_progress(), Progress::known(3, 6));

    app.keys(["h<esc>zg<esc>r"]).await;
    assert_eq!(app.review_progress(), Progress::known(4, 6));
}

/// `r` on a file of the combined diff covers it in every selected commit that changes it.
#[tokio::test(flavor = "multi_thread")]
async fn r_on_a_file_of_the_combined_diff_marks_it_in_every_commit() {
    let repo = added_then_removed();
    let mut app = TestApp::launch(repo.root()).await;
    assert_eq!(app.review_progress(), Progress::known(0, 5));

    app.keys(["zg<esc>vj<esc>lr"]).await;

    // The two hunks of the older commit and the one of the newer commit.
    assert_eq!(app.review_progress(), Progress::known(3, 5));
    assert_eq!(app.commit_progress("first"), Some(Progress::known(2, 3)));
    assert_eq!(app.commit_progress("second"), Some(Progress::known(1, 2)));
}

/// A selection of commits is the commits between two ends, named by their changes, so it follows what the agent does to
/// the stack: a commit that the agent inserts between the ends joins the range, an end that the agent abandons steps
/// inward to the nearest commit that is left, and a single commit that the agent abandons is replaced by its child.
#[rstest]
#[case::an_inserted_commit_joins_the_range("zg<esc>vj", "insert", Some(3), None)]
#[case::an_abandoned_end_steps_inward("zg<esc>vj", "abandon the middle", Some(1), Some("newest"))]
#[case::a_single_abandoned_commit_gives_way_to_its_child("zg<esc>j", "abandon the middle", Some(1), Some("newest"))]
#[tokio::test(flavor = "multi_thread")]
async fn a_selection_of_commits_follows_the_agent_s_rewrites(
    #[case] keys: &str,
    #[case] rewrite: &str,
    #[case] count: Option<usize>,
    #[case] selected_title: Option<&str>,
) {
    let (mut repo, _) = three_commits();
    let (middle, newest) = (repo.find("middle"), repo.find("newest"));
    let mut app = TestApp::launch(repo.root()).await;
    app.keys([keys]).await;

    match rewrite {
        "insert" => {
            let inserted = repo.commit(&[&middle], "inserted", &[("i", Some("i\n"))]);
            let newest = repo.rebase(&newest, &inserted);
            repo.edit(&newest);
        }
        _ => repo.abandon(&middle),
    }

    let expected_commit = selected_title.map(|title| repo.find(title).change_id());
    app.wait_until_state(|app| {
        let count_matches = app.files_pane().header().shown.map(|shown| shown.count) == count;
        let commit_matches = expected_commit
            .as_ref()
            .is_none_or(|expected| app.head_path().commit.as_ref().map(|commit| &commit.id) == Some(expected));

        count_matches && commit_matches
    })
    .await;
}

/// In the combined diff of several commits, a hunk holds the commits that changed its lines, and not a commit that
/// changed only other lines of its file: the older commit changed `l2` and the newer one `l18`. `titles` are those of
/// the commit that holds the hunk and of the other commit.
#[rstest]
#[case::older_commit_s_line("ll", 0, ["first", "second"])]
#[case::newer_commit_s_line("llj", 1, ["second", "first"])]
#[tokio::test(flavor = "multi_thread")]
async fn a_hunk_of_the_combined_diff_holds_the_commits_that_changed_its_lines(
    #[case] keys: &str,
    #[case] hunk: usize,
    #[case] titles: [&str; 2],
) {
    let repo = added_then_removed();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys([
        // Scroll to the top of the stack, select two commits, and exit extend mode.
        "zg", "<esc>", "vj", "<esc>", // Perform the tested action on the range.
        keys,
    ])
    .await;

    assert_eq!(
        app.head_path().steps,
        [
            PathStep::File(RepoPath::new("f")),
            PathStep::Hunk { index: hunk, count: 2 },
        ]
    );
    let position_titles = app
        .state()
        .position_commits()
        .into_iter()
        .map(|index| app.state().commits()[index].title())
        .collect_vec();
    assert_eq!(position_titles, [titles[0]]);
    let selected = app
        .state()
        .selection()
        .commits()
        .map(|commits| {
            let (anchor, head) = commits.ends();
            (anchor.clone(), head.clone())
        })
        .expect("a range is selected");
    assert_eq!(
        selected,
        (repo.find("second").change_id(), repo.find("first").change_id())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn combined_files_show_their_own_hunk_counts() {
    let repo = round_trips();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["%"]).await;

    assert_eq!(app.file_progress("src/a.rs"), Some(Progress::known(0, 2)));
    // `src/b.rs` is touched by both commits (`first` adds it, `second` appends a line), which produces 1 combined hunk.
    assert_eq!(app.file_progress("src/b.rs"), Some(Progress::known(0, 1)));
}

/// Selecting all commits (`%`), all files (`l%`), and stepping through every combined hunk (`lrrrr...`) reviews every
/// code hunk in the stack — including single-commit files, overlapping edits, 1-to-many split hunks, and cancelled-out
/// files — both step by step and in a single held burst (`%l%lrrrrrr`), without blocking or prematurely marking unread
/// hunks.
#[rstest]
#[case::step_by_step(false)]
#[case::held_burst(true)]
#[tokio::test(flavor = "multi_thread")]
async fn reviewing_every_combined_hunk_covers_single_overlapping_split_and_vanished_files(#[case] burst: bool) {
    let mut repo = TestRepo::init();
    let base_split = numbered_lines(1..=20, &[]);
    let c1_split = numbered_lines(1..=20, &(2..=18).collect_vec());
    // Reverting the middle lines splits `first`'s single hunk into two separate combined hunks.
    let c2_split = numbered_lines(1..=20, &(2..=6).chain(14..=18).collect_vec());

    let trunk = repo.commit(
        &[],
        "trunk",
        &[
            ("reverted.rs", Some("orig\n")),
            ("shared.rs", Some("fn a() { 1 }\n")),
            ("split.rs", Some(&base_split)),
        ],
    );
    repo.set_trunk(&trunk);

    let first = repo.commit(
        &[&trunk],
        "first",
        &[
            ("only_first.rs", Some("fn only() {}\n")),
            ("reverted.rs", Some("temp\n")),
            ("shared.rs", Some("fn a() { 2 }\n")),
            ("split.rs", Some(&c1_split)),
            ("vanished.rs", Some("fn scratch() {}\n")),
        ],
    );
    let second = repo.commit(
        &[&first],
        "second",
        &[
            ("reverted.rs", Some("orig\n")),
            ("shared.rs", Some("fn a() { 3 }\n")),
            ("split.rs", Some(&c2_split)),
            ("vanished.rs", None),
        ],
    );
    repo.edit(&second);

    let mut app = TestApp::launch(repo.root()).await;
    // `first`: 1 desc + 5 file hunks = 6; `second`: 1 desc + 4 file hunks = 5; total = 11.
    assert_eq!(app.review_progress(), Progress::known(0, 11));

    if burst {
        app.keys(["%l%lrrrrrr"]).await;
        assert_eq!(app.commit_progress("first"), Some(Progress::known(5, 6)));
        assert_eq!(app.commit_progress("second"), Some(Progress::known(4, 5)));
        assert_eq!(app.review_progress(), Progress::known(9, 11));
        assert_matches!(app.notice(), Some(Notice::Info(Info::Emptied(Emptied::Review))));
        return;
    }

    app.keys(["%l%"]).await;
    let commit = app.shown_commit().expect("combined commit is shown");
    let files = commit
        .files()
        .iter()
        .map(|file| (file.path.as_ref(), file.status))
        .collect_vec();
    assert_eq!(
        files,
        [
            ("only_first.rs", FileStatus::Added),
            ("reverted.rs", FileStatus::Unchanged),
            ("shared.rs", FileStatus::Modified),
            ("split.rs", FileStatus::Modified),
            ("vanished.rs", FileStatus::Unchanged),
        ]
    );
    assert_eq!(app.file_progress("split.rs"), Some(Progress::known(0, 2)));
    assert_eq!(app.file_progress("reverted.rs"), Some(Progress::known(0, 1)));
    assert_eq!(app.file_progress("vanished.rs"), Some(Progress::known(0, 1)));

    // Enter diff pane (`only_first.rs` hunk 0) and mark hunks one by one.
    app.keys(["l"]).await;
    // 1. `only_first.rs` (single-commit file): marks `first` immediately.
    app.keys(["r"]).await;
    assert_eq!(app.file_progress("only_first.rs"), Some(Progress::known(1, 1)));
    assert_eq!(app.commit_progress("first"), Some(Progress::known(1, 6)));

    // 2. `reverted.rs` (cancelled-out edit): covers both commits.
    app.keys(["r"]).await;
    assert_eq!(app.file_progress("reverted.rs"), Some(Progress::known(1, 1)));
    assert_eq!(app.commit_progress("first"), Some(Progress::known(2, 6)));
    assert_eq!(app.commit_progress("second"), Some(Progress::known(1, 5)));

    // 3. `shared.rs` (overlapping edit): covers both commits.
    app.keys(["r"]).await;
    assert_eq!(app.file_progress("shared.rs"), Some(Progress::known(1, 1)));
    assert_eq!(app.commit_progress("first"), Some(Progress::known(3, 6)));
    assert_eq!(app.commit_progress("second"), Some(Progress::known(2, 5)));

    // 4. `split.rs` hunk 0 of 2: marks ONLY hunk 0 (1/2) and advances to hunk 1 without covering `first` or `second`.
    app.keys(["r"]).await;
    assert_eq!(app.file_progress("split.rs"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("first"), Some(Progress::known(3, 6)));
    assert_eq!(app.commit_progress("second"), Some(Progress::known(2, 5)));
    assert_eq!(
        app.head_path().steps,
        [
            PathStep::File(RepoPath::new("split.rs")),
            PathStep::Hunk { index: 1, count: 2 },
        ]
    );

    // 5. `split.rs` hunk 1 of 2: completes `split.rs` (2/2) and covers both commits.
    app.keys(["r"]).await;
    assert_eq!(app.file_progress("split.rs"), Some(Progress::known(2, 2)));
    assert_eq!(app.commit_progress("first"), Some(Progress::known(4, 6)));
    assert_eq!(app.commit_progress("second"), Some(Progress::known(3, 5)));

    // 6. `vanished.rs` (added then deleted): completes the last code hunk in the stack.
    app.keys(["r"]).await;
    assert_eq!(app.file_progress("vanished.rs"), Some(Progress::known(1, 1)));
    assert_eq!(app.commit_progress("first"), Some(Progress::known(5, 6)));
    assert_eq!(app.commit_progress("second"), Some(Progress::known(4, 5)));
    assert_eq!(app.review_progress(), Progress::known(9, 11));
    assert_matches!(app.notice(), Some(Notice::Info(Info::Emptied(Emptied::Review))));
}

/// Combined marks cover intermediate commits only while the commits still compose into that reviewed final state:
/// abandoning or amending a later commit invalidates coverage on the earlier commit.
#[rstest]
#[case::abandon(true)]
#[case::amend(false)]
#[tokio::test(flavor = "multi_thread")]
async fn abandoning_or_amending_a_commit_invalidates_combined_coverage(#[case] abandon: bool) {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[("shared.rs", Some("fn a() { 1 }\n"))]);
    repo.set_trunk(&trunk);
    let first = repo.commit(
        &[&trunk],
        "first",
        &[("shared.rs", Some("fn a() { 2 }\n")), ("tmp.rs", Some("scratch\n"))],
    );
    let second = repo.commit(
        &[&first],
        "second",
        &[("shared.rs", Some("fn a() { 3 }\n")), ("tmp.rs", None)],
    );
    repo.edit(&second);

    let mut app = TestApp::launch(repo.root()).await;
    // Mark all files in the combined Files pane (`%l%r`), covering both `shared.rs` and cancelled-out `tmp.rs`.
    app.keys(["%l%r"]).await;
    assert_eq!(app.commit_progress("first"), Some(Progress::known(2, 3)));
    assert_eq!(app.commit_progress("second"), Some(Progress::known(2, 3)));

    if abandon {
        repo.abandon(&second);
        app.wait_until_state(|app| app.commit_progress("first") == Some(Progress::known(0, 3)))
            .await;
    } else {
        let updated = repo.rewrite(&second, &[("shared.rs", Some("fn a() { 4 }\n")), ("tmp.rs", None)]);
        repo.edit(&updated);
        // `shared.rs` changed so coverage drops; `tmp.rs` still cancels out so it stays covered (1/3).
        app.wait_until_state(|app| app.commit_progress("first") == Some(Progress::known(1, 3)))
            .await;
        assert_eq!(app.commit_progress("second"), Some(Progress::known(1, 3)));
    }
}

/// Two commits (`first`, `second`) that both touch two separate hunks of `a.rs` (lines 2 and 18), optionally with
/// a cancelled-out `tmp.rs`.
fn two_hunk_stack(with_vanished: bool) -> TestRepo {
    let mut repo = TestRepo::init();
    let base = lines(&[]);
    let first_body = lines(&[(2, "first_2"), (18, "first_18")]);
    let second_body = lines(&[(2, "second_2"), (18, "second_18")]);
    let trunk = repo.commit(&[], "trunk", &[("a.rs", Some(&base))]);
    repo.set_trunk(&trunk);

    let first_files: Vec<(&str, Option<&str>)> = if with_vanished {
        vec![("a.rs", Some(&first_body)), ("tmp.rs", Some("tmp\n"))]
    } else {
        vec![("a.rs", Some(&first_body))]
    };
    let second_files: Vec<(&str, Option<&str>)> = if with_vanished {
        vec![("a.rs", Some(&second_body)), ("tmp.rs", None)]
    } else {
        vec![("a.rs", Some(&second_body))]
    };
    let first = repo.commit(&[&trunk], "first", &first_files);
    let second = repo.commit(&[&first], "second", &second_files);
    repo.edit(&second);

    repo
}

/// Combined hunk marks (both completed files, cancelled-out files, and partial hunk progress) survive a restart and
/// derive stack progress asynchronously on startup.
#[tokio::test(flavor = "multi_thread")]
async fn combined_hunk_marks_and_coverage_survive_a_restart() {
    let repo = two_hunk_stack(true);

    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;

    // Mark hunk 0 of `a.rs` (partial: 1/2), skip hunk 1, and mark `tmp.rs` (complete: 1/1).
    app.keys(["%l%l", "r", "j", "r"]).await;
    assert_eq!(app.file_progress("a.rs"), Some(Progress::known(1, 2)));
    assert_eq!(app.file_progress("tmp.rs"), Some(Progress::known(1, 1)));
    assert_eq!(app.commit_progress("first"), Some(Progress::known(1, 4)));
    assert_eq!(app.commit_progress("second"), Some(Progress::known(1, 4)));

    let mut app = app.restart(repo.root(), state_dir.path()).await;
    assert_eq!(app.commit_progress("first"), Some(Progress::known(1, 4)));
    assert_eq!(app.commit_progress("second"), Some(Progress::known(1, 4)));

    app.keys(["%"]).await;
    assert_eq!(app.file_progress("a.rs"), Some(Progress::known(1, 2)));
    assert_eq!(app.file_progress("tmp.rs"), Some(Progress::known(1, 1)));
}

/// Squashing commits whose combined diff was partially reviewed carries the marked combined hunks straight onto the
/// squashed commit.
#[tokio::test(flavor = "multi_thread")]
async fn squashing_commits_preserves_partial_combined_hunk_marks() {
    let mut repo = two_hunk_stack(false);
    let (first, second) = (repo.find("first"), repo.find("second"));

    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["%ll", "r"]).await;
    assert_eq!(app.file_progress("a.rs"), Some(Progress::known(1, 2)));

    let squashed = repo.squash(&[&second], &first);
    repo.edit(&squashed);

    app.wait_until_state(|app| app.commit_progress("first") == Some(Progress::known(1, 3)))
        .await;

    // Unmarking the preserved combined mark on the squashed commit immediately updates its progress.
    app.keys(["H", "l", "j", "l", "r"]).await;
    assert_eq!(app.commit_progress("first"), Some(Progress::known(0, 3)));

    // Undoing restores the mark; undoing once more reverts the pre-squash combined mark directly.
    app.keys(["u"]).await;
    assert_eq!(app.commit_progress("first"), Some(Progress::known(1, 3)));
    app.keys(["u"]).await;
    assert_eq!(app.commit_progress("first"), Some(Progress::known(0, 3)));
}

/// Unmarking one hunk works cleanly in both directions: unmarking in a single commit breaks combined coverage while
/// keeping that commit's sibling hunks marked, and unmarking one hunk in a combined diff breaks individual commit
/// marks while keeping the sibling combined hunks marked; `u` and `U` undo and redo both.
#[tokio::test(flavor = "multi_thread")]
async fn unmarking_a_hunk_works_bidirectionally_between_single_and_combined_views() {
    let repo = two_hunk_stack(false);

    let mut app = TestApp::launch(repo.root()).await;

    // 1. Mark both combined hunks via `%ll`, then drop to `first` alone and unmark hunk 0.
    app.keys(["%ll", "r", "r"]).await;
    assert_eq!(app.commit_progress("first"), Some(Progress::known(2, 3)));
    assert_eq!(app.commit_progress("second"), Some(Progress::known(2, 3)));

    // Select `first` alone (second row in the stack), enter `a.rs` (after description), and unmark hunk 0.
    app.keys(["H", "zg<esc>", "j", "l", "j", "l", "r"]).await;
    // In `first`, hunk 0 is now unmarked while hunk 1 stays marked; `second` lost combined coverage.
    assert_eq!(app.commit_progress("first"), Some(Progress::known(1, 3)));
    assert_eq!(app.commit_progress("second"), Some(Progress::known(0, 3)));

    // Undo restores combined coverage on both commits; redo unmarks again.
    app.keys(["u"]).await;
    assert_eq!(app.commit_progress("first"), Some(Progress::known(2, 3)));
    assert_eq!(app.commit_progress("second"), Some(Progress::known(2, 3)));
    app.keys(["U"]).await;
    assert_eq!(app.commit_progress("first"), Some(Progress::known(1, 3)));
    assert_eq!(app.commit_progress("second"), Some(Progress::known(0, 3)));

    // 2. Mark both commits individually via Stack-pane `%r`, then unmark ONLY hunk 0 in the combined diff.
    app.keys(["H", "%", "r"]).await;
    assert_eq!(app.commit_progress("first"), Some(Progress::known(3, 3)));
    assert_eq!(app.commit_progress("second"), Some(Progress::known(3, 3)));

    app.keys(["ll", "r"]).await;
    assert_eq!(app.file_progress("a.rs"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("first"), Some(Progress::known(1, 3)));
    assert_eq!(app.commit_progress("second"), Some(Progress::known(1, 3)));

    // Re-marking hunk 0 completes the combined file and restores both commits' code hunks.
    app.keys(["r"]).await;
    assert_eq!(app.file_progress("a.rs"), Some(Progress::known(2, 2)));
    assert_eq!(app.commit_progress("first"), Some(Progress::known(3, 3)));
    assert_eq!(app.commit_progress("second"), Some(Progress::known(3, 3)));

    // Undo brings it back to 1/2.
    app.keys(["u"]).await;
    assert_eq!(app.file_progress("a.rs"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("first"), Some(Progress::known(1, 3)));
    assert_eq!(app.commit_progress("second"), Some(Progress::known(1, 3)));
}

/// Combined hunk marking and restart coverage work on a non-linear (diamond merge) range too.
#[tokio::test(flavor = "multi_thread")]
async fn non_linear_merge_range_supports_combined_hunk_review_and_restart() {
    let mut repo = TestRepo::init();
    let base = lines(&[]);
    let left_body = lines(&[(2, "left_2")]);
    let right_body = lines(&[(18, "right_18")]);
    let merged_body = lines(&[(2, "left_2"), (18, "right_18")]);
    let trunk = repo.commit(&[], "trunk", &[("f.rs", Some(&base))]);
    repo.set_trunk(&trunk);
    let left = repo.commit(&[&trunk], "left", &[("f.rs", Some(&left_body))]);
    let right = repo.commit(&[&trunk], "right", &[("f.rs", Some(&right_body))]);
    let merge = repo.commit(&[&left, &right], "merge", &[("f.rs", Some(&merged_body))]);
    repo.edit(&merge);

    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;

    app.keys(["%l%l", "r"]).await;
    assert_eq!(app.file_progress("f.rs"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("left"), Some(Progress::known(0, 2)));
    assert_eq!(app.commit_progress("right"), Some(Progress::known(0, 2)));

    app.keys(["r"]).await;
    assert_eq!(app.file_progress("f.rs"), Some(Progress::known(2, 2)));
    assert_eq!(app.commit_progress("left"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("right"), Some(Progress::known(1, 2)));

    let app = app.restart(repo.root(), state_dir.path()).await;
    assert_eq!(app.commit_progress("left"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("right"), Some(Progress::known(1, 2)));
}

/// Renaming a file and recreating an identical copy at the original path produces distinct combined keys whose marks
/// cover both commits cleanly live and after restart.
#[tokio::test(flavor = "multi_thread")]
async fn rename_and_recreate_identical_file_covers_both_commits_and_survives_restart() {
    let mut repo = TestRepo::init();
    let body = lines(&[]);
    let trunk = repo.commit(&[], "trunk", &[("a.rs", Some(&body))]);
    repo.set_trunk(&trunk);
    let first = repo.commit(&[&trunk], "first", &[("a.rs", None), ("b.rs", Some(&body))]);
    let second = repo.commit(&[&first], "second", &[("a.rs", Some(&body))]);
    repo.edit(&second);

    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;

    app.keys(["%l%l", "r", "r"]).await;
    assert_eq!(app.commit_progress("first"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("second"), Some(Progress::known(1, 2)));

    let app = app.restart(repo.root(), state_dir.path()).await;
    assert_eq!(app.commit_progress("first"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("second"), Some(Progress::known(1, 2)));
}

/// A diamond merge where one branch renames `a.rs -> b.rs`, another edits `a.rs`, and the merge keeps `b.rs` and
/// deletes `a.rs` merges all four commit files under `b.rs` with no spurious `Unchanged` entry for `a.rs`.
#[tokio::test(flavor = "multi_thread")]
async fn diamond_merge_with_rename_and_modify_covers_all_commits_without_spurious_unchanged() {
    let mut repo = TestRepo::init();
    let base = lines(&[]);
    let left_body = lines(&[(2, "left_2")]);
    let right_body = lines(&[(18, "right_18")]);
    let merged_body = lines(&[(2, "left_2"), (18, "right_18")]);
    let trunk = repo.commit(&[], "trunk", &[("a.rs", Some(&base))]);
    repo.set_trunk(&trunk);
    let left = repo.commit(&[&trunk], "left", &[("a.rs", None), ("b.rs", Some(&left_body))]);
    let right = repo.commit(&[&trunk], "right", &[("a.rs", Some(&right_body))]);
    let merge = repo.commit(
        &[&left, &right],
        "merge",
        &[("a.rs", None), ("b.rs", Some(&merged_body))],
    );
    repo.edit(&merge);

    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;

    app.keys(["%l%"]).await;
    let commit = app.shown_commit().expect("combined commit is shown");
    let files = commit
        .files()
        .iter()
        .map(|file| (file.path.as_ref(), file.status))
        .collect_vec();
    assert_eq!(files, [("b.rs", FileStatus::Modified)]);

    app.keys(["l", "r", "r"]).await;
    assert_eq!(app.commit_progress("left"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("right"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("merge"), Some(Progress::known(2, 3)));

    let app = app.restart(repo.root(), state_dir.path()).await;
    assert_eq!(app.commit_progress("left"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("right"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("merge"), Some(Progress::known(2, 3)));
}

/// Edit -> rename -> delete collapses into a single `Deleted a.rs` combined entry that covers all three commits both
/// live and after restart, with no spurious `Unchanged b.rs`.
#[tokio::test(flavor = "multi_thread")]
async fn edit_rename_delete_collapses_into_one_deleted_entry_and_survives_restart() {
    let mut repo = TestRepo::init();
    let base = lines(&[]);
    let edited = lines(&[(2, "edited")]);
    let trunk = repo.commit(&[], "trunk", &[("a.rs", Some(&base))]);
    repo.set_trunk(&trunk);
    let c1 = repo.commit(&[&trunk], "c1", &[("a.rs", Some(&edited))]);
    let c2 = repo.commit(&[&c1], "c2", &[("a.rs", None), ("b.rs", Some(&edited))]);
    let c3 = repo.commit(&[&c2], "c3", &[("b.rs", None)]);
    repo.edit(&c3);

    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;

    app.keys(["%l%"]).await;
    let commit = app.shown_commit().expect("combined commit is shown");
    let files = commit
        .files()
        .iter()
        .map(|file| (file.path.as_ref(), file.status))
        .collect_vec();
    assert_eq!(files, [("a.rs", FileStatus::Deleted)]);

    app.keys(["r"]).await;
    assert_eq!(app.commit_progress("c1"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("c2"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("c3"), Some(Progress::known(1, 2)));

    let app = app.restart(repo.root(), state_dir.path()).await;
    assert_eq!(app.commit_progress("c1"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("c2"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("c3"), Some(Progress::known(1, 2)));
}

/// Edit -> rename away -> recreate keeps the recreated file's history separate from the renamed file: marking only the
/// recreated `a.rs` covers only `c3` and leaves `c1` and `c2` unreviewed, both live and after restart.
#[tokio::test(flavor = "multi_thread")]
async fn edit_rename_away_recreate_does_not_claim_pre_rename_commits() {
    let mut repo = TestRepo::init();
    let base = lines(&[]);
    let edited = lines(&[(2, "edited")]);
    let fresh = "brand new a.rs\n";
    let trunk = repo.commit(&[], "trunk", &[("a.rs", Some(&base))]);
    repo.set_trunk(&trunk);
    let c1 = repo.commit(&[&trunk], "c1", &[("a.rs", Some(&edited))]);
    let c2 = repo.commit(&[&c1], "c2", &[("a.rs", None), ("b.rs", Some(&edited))]);
    let c3 = repo.commit(&[&c2], "c3", &[("a.rs", Some(fresh))]);
    repo.edit(&c3);

    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;

    // Mark ONLY `a.rs` (`%lr`): must cover `c3` alone, not `c1` or `c2`.
    app.keys(["%lr"]).await;
    assert_eq!(app.commit_progress("c3"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("c2"), Some(Progress::known(0, 2)));
    assert_eq!(app.commit_progress("c1"), Some(Progress::known(0, 2)));

    let app = app.restart(repo.root(), state_dir.path()).await;
    assert_eq!(app.commit_progress("c3"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("c2"), Some(Progress::known(0, 2)));
    assert_eq!(app.commit_progress("c1"), Some(Progress::known(0, 2)));
}

/// Cross-commit copies (both when the copying commit shows `Added` and when it also edits the source) and overwritten
/// paths (`edit -> delete -> rename over`) cover their constituent commits consistently live and after restart.
#[rstest]
#[case::cross_commit_copy(false)]
#[case::explicit_copy_with_source_edit(true)]
#[tokio::test(flavor = "multi_thread")]
async fn cross_commit_copy_covers_commits_live_and_after_restart(#[case] edit_source_in_second: bool) {
    let mut repo = TestRepo::init();
    let base = lines(&[]);
    let first_a = lines(&[(2, "first_2")]);
    let second_a = lines(&[(2, "first_2"), (10, "second_10")]);
    let second_b = lines(&[(2, "first_2"), (18, "second_18")]);
    let trunk = repo.commit(&[], "trunk", &[("a.rs", Some(&base))]);
    repo.set_trunk(&trunk);
    let first = repo.commit(&[&trunk], "first", &[("a.rs", Some(&first_a))]);
    let second_files: Vec<(&str, Option<&str>)> = if edit_source_in_second {
        vec![("a.rs", Some(&second_a)), ("b.rs", Some(&second_b))]
    } else {
        vec![("b.rs", Some(&second_b))]
    };
    let second = repo.commit(&[&first], "second", &second_files);
    repo.edit(&second);

    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;

    // Mark `b.rs` (`%ljr`).
    app.keys(["%ljr"]).await;
    let expected_second = if edit_source_in_second {
        Progress::known(1, 3)
    } else {
        Progress::known(1, 2)
    };
    assert_eq!(app.commit_progress("first"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("second"), Some(expected_second));

    let app = app.restart(repo.root(), state_dir.path()).await;
    assert_eq!(app.commit_progress("first"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("second"), Some(expected_second));
}

#[tokio::test(flavor = "multi_thread")]
async fn overwritten_path_after_delete_and_rename_survives_restart() {
    let mut repo = TestRepo::init();
    let base_a = lines(&[]);
    let edited_a = lines(&[(2, "edited_a")]);
    let base_b = numbered_lines(1..=10, &[]);
    let trunk = repo.commit(&[], "trunk", &[("a.rs", Some(&base_a)), ("b.rs", Some(&base_b))]);
    repo.set_trunk(&trunk);
    let c1 = repo.commit(&[&trunk], "c1", &[("a.rs", Some(&edited_a))]);
    let c2 = repo.commit(&[&c1], "c2", &[("a.rs", None)]);
    let c3 = repo.commit(&[&c2], "c3", &[("b.rs", None), ("a.rs", Some(&base_b))]);
    repo.edit(&c3);

    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;

    // Both `a.rs` and `b.rs` (`Deleted b.rs`) must be reviewable in `%l%lrr` without getting stuck at `0/?`.
    app.keys(["%l%lrr"]).await;
    assert_eq!(app.file_progress("a.rs"), Some(Progress::known(1, 1)));
    assert_eq!(app.file_progress("b.rs"), Some(Progress::known(1, 1)));
    assert_eq!(app.commit_progress("c1"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("c2"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("c3"), Some(Progress::known(1, 2)));

    let mut app = app.restart(repo.root(), state_dir.path()).await;
    assert_eq!(app.commit_progress("c1"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("c2"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("c3"), Some(Progress::known(1, 2)));
    app.keys(["%l"]).await;
    assert_eq!(app.file_progress("a.rs"), Some(Progress::known(1, 1)));
    assert_eq!(app.file_progress("b.rs"), Some(Progress::known(1, 1)));
}

/// Rename `a.rs -> b.rs`, delete `b.rs`, then recreate an unrelated `b.rs`: the deleted-after-rename chain routes to
/// `Deleted a.rs` rather than the recreated `Added b.rs`, so both entries are reviewable and survive restart.
#[tokio::test(flavor = "multi_thread")]
async fn rename_delete_recreate_at_renamed_path_covers_all_commits_and_survives_restart() {
    let mut repo = TestRepo::init();
    let base_a = lines(&[]);
    let fresh_b = "completely fresh b.rs\n";
    let trunk = repo.commit(&[], "trunk", &[("a.rs", Some(&base_a))]);
    repo.set_trunk(&trunk);
    let c1 = repo.commit(&[&trunk], "c1", &[("a.rs", None), ("b.rs", Some(&base_a))]);
    let c2 = repo.commit(&[&c1], "c2", &[("b.rs", None)]);
    let c3 = repo.commit(&[&c2], "c3", &[("b.rs", Some(fresh_b))]);
    repo.edit(&c3);

    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;

    app.keys(["%l%lrr"]).await;
    assert_eq!(app.file_progress("a.rs"), Some(Progress::known(1, 1)));
    assert_eq!(app.file_progress("b.rs"), Some(Progress::known(1, 1)));
    assert_eq!(app.commit_progress("c1"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("c2"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("c3"), Some(Progress::known(1, 2)));

    let app = app.restart(repo.root(), state_dir.path()).await;
    assert_eq!(app.commit_progress("c1"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("c2"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("c3"), Some(Progress::known(1, 2)));
}

/// Rename `a.rs -> b.rs`, recreate `a.rs`, then edit `a.rs`: `a.rs`'s combined diff compares against pre-rename
/// `a.rs`, so its group key includes the renaming commit and coverage survives restart without covering `c1`.
#[tokio::test(flavor = "multi_thread")]
async fn rename_away_recreate_and_edit_survives_restart() {
    let mut repo = TestRepo::init();
    let base_a = lines(&[]);
    let fresh_a = "fresh line 1\nfresh line 2\n";
    let edited_a = "fresh line 1\nfresh line 2\nfresh line 3\n";
    let trunk = repo.commit(&[], "trunk", &[("a.rs", Some(&base_a))]);
    repo.set_trunk(&trunk);
    let c1 = repo.commit(&[&trunk], "c1", &[("a.rs", None), ("b.rs", Some(&base_a))]);
    let c2 = repo.commit(&[&c1], "c2", &[("a.rs", Some(fresh_a))]);
    let c3 = repo.commit(&[&c2], "c3", &[("a.rs", Some(edited_a))]);
    repo.edit(&c3);

    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;

    app.keys(["%lr"]).await;
    assert_eq!(app.commit_progress("c1"), Some(Progress::known(0, 2)));
    assert_eq!(app.commit_progress("c2"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("c3"), Some(Progress::known(1, 2)));

    let app = app.restart(repo.root(), state_dir.path()).await;
    assert_eq!(app.commit_progress("c1"), Some(Progress::known(0, 2)));
    assert_eq!(app.commit_progress("c2"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("c3"), Some(Progress::known(1, 2)));
}

/// Divergent copies sharing one `ChangeId` that both modify the same file use a single-change `ChangeGroup` so
/// combined hunk review covers both copies live and after restart.
#[tokio::test(flavor = "multi_thread")]
async fn divergent_copies_sharing_change_id_cover_both_copies_and_survive_restart() {
    let mut repo = TestRepo::init();
    let base = lines(&[]);
    let older_body = lines(&[(2, "older_2")]);
    let newer_body = lines(&[(2, "newer_2")]);
    let trunk = repo.commit(&[], "trunk", &[("f.rs", Some(&base))]);
    repo.set_trunk(&trunk);
    let older = repo.commit(&[&trunk], "copy older", &[("f.rs", Some(&older_body))]);
    let newer = repo.diverge(&older, &[("f.rs", Some(&newer_body))]);
    let newer = repo.describe(&newer, "copy newer");
    let newer = repo.rebase(&newer, &older);
    repo.edit(&newer);

    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;

    app.keys(["%l%lr"]).await;
    assert_eq!(app.commit_progress("copy older"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("copy newer"), Some(Progress::known(1, 2)));
    assert_eq!(app.review_progress(), Progress::known(2, 4));

    let app = app.restart(repo.root(), state_dir.path()).await;
    assert_eq!(app.commit_progress("copy older"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("copy newer"), Some(Progress::known(1, 2)));
    assert_eq!(app.review_progress(), Progress::known(2, 4));
}

/// Running a combined search does not hijack `r` in the comments list (`sc`), and reopening a combined search (`s/r`)
/// after leaving `%` and reloading the stack waits for the refreshed combined search before marking.
#[tokio::test(flavor = "multi_thread")]
async fn combined_search_does_not_hijack_comments_list_and_reopening_waits_for_reload() {
    let mut repo = stack();
    let second = repo.find("second: add c");
    let mut app = TestApp::launch(repo.root()).await;

    // 1. Add a multi-commit file comment on `src/c.rs`, run a combined files search for `lib.rs`, close it, then mark
    // the comment from `sc`.
    app.keys(["%l", "cc", "Multi-commit file note.", "<enter>"]).await;
    app.keys(["/lib.rs<enter><esc>"]).await;
    app.keys(["sc", "r"]).await;
    assert_eq!(app.commit_progress("second: add c"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("first: add b"), Some(Progress::known(0, 2)));

    // 2. Undo, leave `%`, trigger a stack reload, then reopen the combined search and press `r` in one burst (`s/r`).
    app.keys(["u", "<esc>", "H", "j"]).await;
    let described = repo.describe(&second, "second: described");
    repo.edit(&described);
    app.wait_until_state(|app| app.commit_progress("second: described").is_some())
        .await;

    app.keys(["s/r"]).await;
    assert_eq!(app.commit_progress("first: add b"), Some(Progress::known(1, 2)));
}

/// Deleting `a.rs`, recreating a similar `a.rs`, then renaming `a.rs -> d.rs` emits `d.rs` with `Rename(a.rs)` and no
/// spurious `Unchanged a.rs`, and marking `d.rs` covers all three commits both live and after restart.
#[tokio::test(flavor = "multi_thread")]
async fn delete_recreate_and_rename_covers_all_commits_without_spurious_unchanged() {
    let mut repo = TestRepo::init();
    let base = lines(&[]);
    let recreated = lines(&[(2, "recreated")]);
    let trunk = repo.commit(&[], "trunk", &[("a.rs", Some(&base))]);
    repo.set_trunk(&trunk);
    let c1 = repo.commit(&[&trunk], "c1", &[("a.rs", None)]);
    let c2 = repo.commit(&[&c1], "c2", &[("a.rs", Some(&recreated))]);
    let c3 = repo.commit(&[&c2], "c3", &[("a.rs", None), ("d.rs", Some(&recreated))]);
    repo.edit(&c3);

    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;

    app.keys(["%l%"]).await;
    let commit = app.shown_commit().expect("combined commit is shown");
    let files = commit
        .files()
        .iter()
        .map(|file| (file.path.as_ref(), file.status))
        .collect_vec();
    assert_eq!(files, [("d.rs", FileStatus::Modified)]);

    app.keys(["r"]).await;
    assert_eq!(app.commit_progress("c1"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("c2"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("c3"), Some(Progress::known(1, 2)));

    let app = app.restart(repo.root(), state_dir.path()).await;
    assert_eq!(app.commit_progress("c1"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("c2"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("c3"), Some(Progress::known(1, 2)));
}

/// A multi-hop rename chain ending in deletion (`a -> b -> c -> delete` after an earlier `delete b`) routes the chain
/// onto its origin `Deleted a.rs` rather than the intermediate `Deleted b.rs`, covering all four commits cleanly.
#[tokio::test(flavor = "multi_thread")]
async fn multi_hop_rename_then_delete_routes_to_origin_deleted_entry() {
    let mut repo = TestRepo::init();
    let base_a = lines(&[]);
    let base_b = numbered_lines(1..=10, &[]);
    let trunk = repo.commit(&[], "trunk", &[("a.rs", Some(&base_a)), ("b.rs", Some(&base_b))]);
    repo.set_trunk(&trunk);
    let c1 = repo.commit(&[&trunk], "c1", &[("b.rs", None)]);
    let c2 = repo.commit(&[&c1], "c2", &[("a.rs", None), ("b.rs", Some(&base_a))]);
    let c3 = repo.commit(&[&c2], "c3", &[("b.rs", None), ("c.rs", Some(&base_a))]);
    let c4 = repo.commit(&[&c3], "c4", &[("c.rs", None)]);
    repo.edit(&c4);

    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;

    // Marking `a.rs` covers `c2`, `c3`, `c4` while leaving `c1` (`Deleted b.rs`) unreviewed.
    app.keys(["%lr"]).await;
    assert_eq!(app.commit_progress("c1"), Some(Progress::known(0, 2)));
    assert_eq!(app.commit_progress("c2"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("c3"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("c4"), Some(Progress::known(1, 2)));

    // Marking `b.rs` as well completes all four commits and survives restart.
    app.keys(["r"]).await;
    assert_eq!(app.commit_progress("c1"), Some(Progress::known(1, 2)));

    let app = app.restart(repo.root(), state_dir.path()).await;
    assert_eq!(app.commit_progress("c1"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("c2"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("c3"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("c4"), Some(Progress::known(1, 2)));
}

/// On a linear range, renaming `a.rs -> b.rs` then creating and deleting an unrelated `a.rs` keeps `a.rs` as a
/// separate `Unchanged` entry rather than absorbing `c2`/`c3` into `b.rs`.
#[tokio::test(flavor = "multi_thread")]
async fn linear_rename_then_recreate_and_delete_keeps_unchanged_entry_separate() {
    let mut repo = TestRepo::init();
    let base_a = lines(&[]);
    let temp_a = "temporary unrelated a.rs\n";
    let trunk = repo.commit(&[], "trunk", &[("a.rs", Some(&base_a))]);
    repo.set_trunk(&trunk);
    let c1 = repo.commit(&[&trunk], "c1", &[("a.rs", None), ("b.rs", Some(&base_a))]);
    let c2 = repo.commit(&[&c1], "c2", &[("a.rs", Some(temp_a))]);
    let c3 = repo.commit(&[&c2], "c3", &[("a.rs", None)]);
    repo.edit(&c3);

    let mut app = TestApp::launch(repo.root()).await;

    app.keys(["%l"]).await;
    let commit = app.shown_commit().expect("combined commit is shown");
    let files = commit
        .files()
        .iter()
        .map(|file| (file.path.as_ref(), file.status))
        .collect_vec();
    assert_eq!(files, [("a.rs", FileStatus::Unchanged), ("b.rs", FileStatus::Modified)]);

    // Mark only `b.rs` (`jr` from `a.rs`): covers `c1`, NOT `c2` or `c3`.
    app.keys(["j", "r"]).await;
    assert_eq!(app.commit_progress("c1"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("c2"), Some(Progress::known(0, 2)));
    assert_eq!(app.commit_progress("c3"), Some(Progress::known(0, 2)));

    // After marking `b.rs`, `r` wraps to the unreviewed `a.rs`; pressing `r` covers `c2` and `c3`.
    app.keys(["r"]).await;
    assert_eq!(app.commit_progress("c2"), Some(Progress::known(1, 2)));
    assert_eq!(app.commit_progress("c3"), Some(Progress::known(1, 2)));
}
