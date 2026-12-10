use std::assert_matches;

use indoc::indoc;
use itertools::Itertools as _;
use model::RepoPath;
use repo_fixture::TestRepo;
use rstest::rstest;
use tempfile::TempDir;

use super::{TestApp, support::*};
use crate::{
    Event,
    models::{DiffItem, FilesLine, PaneModel, PathStep, RowSides, Shown, SideLine},
};

/// Where a comment on text of a range of several commits shows depends on the range's commits, and not on whether the
/// app listed the range's files, which it does only while the selection is on the range. So after a restart, which
/// selects one commit, the comments list still lists the comment.
#[tokio::test(flavor = "multi_thread")]
async fn a_comment_on_text_of_a_range_is_listed_after_a_restart() {
    let repo = stack();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    app.keys(["zg<esc>vze<esc>lll"]).await;
    app.write_comment("On a line of two commits.").await;
    app.keys(["Hzg<esc>"]).await;
    app.write_comment("On one commit.").await;
    app.keys(["sc"]).await;
    assert_eq!(app.list_panel().header().len, 2);
    app.keys(["<esc>"]).await;
    let mut app = app.restart(repo.root(), state_dir.path()).await;
    app.keys(["sc"]).await;
    app.settle().await;

    assert_eq!(app.list_panel().header().len, 2);
}

/// When a worker locates a comment in an older stack, and its answer arrives after the next stack, the app ignores the
/// answer and locates the comment again in the newer stack.
#[tokio::test(flavor = "multi_thread")]
async fn a_comment_located_in_an_older_stack_is_located_again_in_the_newer_one() {
    let repo = two_hunks();
    let mut app = TestApp::launch(repo.root()).await;
    // From the commit to the file, its second hunk, and the hunk's fifth row, the added line `eighteen`.
    app.keys(["ljljljjjj"]).await;
    app.write_comment("Spell it out.").await;
    app.keys(["sc<enter>"]).await;
    assert!(
        app.list_panel()
            .lines()
            .any(|line| line.row.plain_text().contains("open f:18"))
    );

    // The agent adds three lines above, and the test holds back where the worker located the comment.
    let above = indoc! {"
        a
        b
        c
    "};
    repo.write("f", &format!("{above}{}", lines(&[(2, "two"), (18, "eighteen")])));
    let is_location = |event: &Event| matches!(event, Event::Located { .. });
    let held = app.hold_events(is_location, is_location).await;
    // Two more lines above, whose stack arrives before the location in the older stack.
    let above = indoc! {"
        a
        b
        c
        d
        e
    "};
    repo.write("f", &format!("{above}{}", lines(&[(2, "two"), (18, "eighteen")])));
    app.wait_for_event(|event| matches!(event, Event::StackLoaded(_))).await;

    for event in held {
        app.handle(event);
    }

    app.wait_until_state(|app| {
        app.list_panel()
            .lines()
            .any(|line| line.row.plain_text().contains("open f:23"))
    })
    .await;
}

/// A comment whose text the agent moved shows at the text's new place, and a comment whose text the agent changed
/// shows as outdated. The store keeps both comments as the user wrote them, so a restart finds them in the same places.
#[tokio::test(flavor = "multi_thread")]
async fn comments_show_where_their_text_is_now_and_the_store_keeps_them_as_written() {
    let repo = one_file("f", &ten_lines("f"));
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    app.keys(["ljlljj"]).await;
    app.write_comment("Moves down.").await;
    app.keys(["jjjj"]).await;
    app.write_comment("Goes away.").await;
    app.keys(["sc"]).await;
    let rows = app.list_panel().lines().map(|line| line.row.plain_text()).collect_vec();
    assert!(
        rows.iter().any(|row| row.contains("open f:3")) && rows.iter().any(|row| row.contains("open f:7")),
        "{rows:?}"
    );
    app.keys(["<esc>"]).await;
    app.settle().await;
    let written = TestApp::saved_comments(state_dir.path()).await;

    // The agent adds two lines above both and changes the line of the second.
    let changed = ten_lines("f").replace("line 7 of f", "line 7, changed");
    repo.write("f", &format!("new\nlines\n{changed}"));
    app.wait_until_state(|app| app.diff_texts().iter().any(|line| line.text == "line 7, changed"))
        .await;
    let shows_both = |app: &TestApp| {
        let rows = app.list_panel().lines().map(|line| line.row.plain_text()).collect_vec();
        let outdated = app
            .comments()
            .any(|model| model.comment.body.as_ref() == "Goes away." && model.is_outdated);

        rows.iter().any(|row| {
            row.split_whitespace()
                .collect_vec()
                .windows(2)
                .any(|cells| cells == ["open", "f:5"])
        }) && rows
            .iter()
            .any(|row| row.contains("open · outdated") && row.contains("f:7"))
            && outdated
    };
    app.keys(["sc"]).await;
    app.wait_until_state(shows_both).await;
    app.keys(["<esc>"]).await;
    app.close().await;
    assert_eq!(TestApp::saved_comments(state_dir.path()).await, written);

    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    app.keys(["sc"]).await;
    app.wait_until_state(shows_both).await;
    app.close().await;
    assert_eq!(TestApp::saved_comments(state_dir.path()).await, written);
}

/// The agent often changes the line of a token that a comment is on without changing the token, such as when it adds
/// an argument after a name, and the comment stays on the token, also after a restart.
#[tokio::test(flavor = "multi_thread")]
async fn a_comment_on_a_token_follows_it_when_the_agent_edits_its_line() {
    let repo = two_files();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    app.keys(["ljllljj"]).await;
    app.write_comment("Name it after what it does.").await;

    repo.write("a.rs", "pub fn a(x: u8) {}\n");
    app.wait_until_state(|app| app.diff_texts().iter().any(|line| line.text == "pub fn a(x: u8) {}"))
        .await;
    app.settle().await;
    let check = |app: &TestApp| {
        let lines = app.diff_pane().lines().collect_vec();
        let row = lines
            .iter()
            .position(|line| {
                matches!(
                    &line.item,
                    DiffItem::Rows {
                        sides: RowSides::Inline(side),
                        ..
                    } if matches!(&side.line, SideLine::Text(text) if text.text == "pub fn a(x: u8) {}")
                )
            })
            .expect("the diff shows the edited line");
        assert_matches!(
            &lines[row + 1].item,
            DiffItem::Comment { comment, .. }
                if comment.comment.body.as_ref() == "Name it after what it does." && !comment.is_outdated
        );
        let text = app
            .diff_texts()
            .into_iter()
            .find(|line| line.text == "pub fn a(x: u8) {}")
            .unwrap();
        assert_eq!(text.commented, std::slice::from_ref(&(7..8)));
    };
    check(&app);
    let app = app.restart(repo.root(), state_dir.path()).await;
    check(&app);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rename_in_the_working_copy_shows_after_a_snapshot_and_takes_the_comments_along() {
    let changed = ten_lines("old").replace("line 5 of old", "line 5, changed");
    let repo = renaming(&[("old", Some(&changed))]);
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;

    // A comment on the file, from the commit to its first file.
    app.keys(["lj"]).await;
    app.write_comment("Keep this file?").await;
    app.keys(["sc<enter>"]).await;

    let shows_renamed = |app: &TestApp, from: &str, to: &str| {
        let diff = app.diff_pane();

        matches!(
            diff.header().shown,
            Shown::File(file) if file.path.as_ref() == to && file.copied_from.map(AsRef::as_ref) == Some(from)
        ) || diff.lines().any(|line| {
            matches!(
                line.item,
                DiffItem::FileHeader { file, .. }
                    if file.path.as_ref() == to && file.copied_from.map(AsRef::as_ref) == Some(from)
            )
        })
    };

    // The agent renames the file.
    repo.write("new", &changed);
    std::fs::remove_file(repo.root().join("old")).expect("the file can be removed");
    // The comment moves to the new path once a worker found where the file went.
    app.wait_until_state(|app| {
        shows_renamed(app, "old", "new")
            && app
                .list_panel()
                .lines()
                .any(|line| line.row.plain_text().contains("open new"))
    })
    .await;

    // The comment stays on the new path after a restart, as the app finds it there again. The commit is selected, so
    // that the diff pane shows the file whatever the selection fell to when the file went away.
    app.keys(["H"]).await;
    let mut app = app.restart(repo.root(), state_dir.path()).await;
    app.wait_until_state(|app| {
        app.list_panel()
            .lines()
            .any(|line| line.row.plain_text().contains("open new"))
    })
    .await;

    // The agent renames the file again, so the commit renames `old` to `newer`, and the comment follows.
    repo.write("newer", &changed);
    std::fs::remove_file(repo.root().join("new")).expect("the file can be removed");
    app.wait_until_state(|app| {
        shows_renamed(app, "old", "newer")
            && app
                .list_panel()
                .lines()
                .any(|line| line.row.plain_text().contains("open newer"))
    })
    .await;
    app.keys(["H"]).await;
    let mut app = app.restart(repo.root(), state_dir.path()).await;
    app.wait_until_state(|app| {
        app.list_panel()
            .lines()
            .any(|line| line.row.plain_text().contains("open newer"))
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn comments_follow_a_file_that_the_commit_adds_to_another_path() {
    let repo = one_file("added", &ten_lines("added"));
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;

    // A comment on the file's first line, from the commit, which the comments list shows in the list panel.
    app.keys(["ljll"]).await;
    app.write_comment("Why this line?").await;
    app.keys(["sc<enter>"]).await;
    assert!(
        app.list_panel()
            .lines()
            .any(|line| line.row.plain_text().contains("open added:1"))
    );

    // The agent moves the file, and changes another of its lines, so the commit adds it at the new path.
    let changed = ten_lines("added").replace("line 9 of added", "line 9, changed");
    repo.write("moved", &changed);
    std::fs::remove_file(repo.root().join("added")).expect("the file can be removed");
    app.wait_until_state(|app| {
        app.list_panel()
            .lines()
            .any(|line| line.row.plain_text().contains("open moved:1"))
    })
    .await;

    // The comment stays on the new path after a restart, as the app finds it there again. The commit is selected, so
    // that the diff pane shows the file whatever the selection fell to when the file went away.
    app.keys(["H"]).await;
    let mut app = app.restart(repo.root(), state_dir.path()).await;
    app.wait_until_state(|app| {
        app.list_panel()
            .lines()
            .any(|line| line.row.plain_text().contains("open moved:1"))
    })
    .await;
}

/// The app keeps the texts of the full diffs only for the commits near the focus, so a comment on an old commit must
/// find its lines without them, also when its lines changed while the app was closed.
#[tokio::test(flavor = "multi_thread")]
async fn a_sent_comment_far_from_the_focus_finds_its_changed_lines_after_a_restart() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[]);
    repo.set_trunk(&trunk);
    let oldest = repo.commit(
        &[&trunk],
        "oldest",
        &[(
            "a.rs",
            Some(indoc! {"
                fn a() {
                    1
                }
            "}),
        )],
    );
    let mut newest = oldest.clone();
    for index in 1..6 {
        let path = format!("f{index}.rs");
        newest = repo.commit(&[&newest], &format!("commit {index}"), &[(&path, Some("x\n"))]);
    }

    repo.edit(&newest);
    let commit_3 = repo.find("commit 3").change_id();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    // The hunk of `a.rs` in the oldest commit, which comes first in review order after the commit's description.
    app.keys(["suj<enter>"]).await;
    app.write_comment("Why 1?").await;
    // Send the comment, then move to the middle commit so the next start restores it instead of the oldest commit.
    app.keys(["sc%y<enter>hhhzg<esc>jj"]).await;
    assert_eq!(app.selection().head.commit(), Some(&commit_3));
    app.close().await;

    repo.rewrite(
        &oldest,
        &[(
            "a.rs",
            Some(indoc! {"
                fn a() {
                    2
                }
            "}),
        )],
    );
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    app.keys(["sc"]).await;

    assert!(
        app.comments()
            .any(|model| { model.comment.body.as_ref() == "Why 1?" && model.comment.yanked && model.is_outdated })
    );
}

/// A comment on lines of the combined diff anchors to the text that the diff shows, the version of the newest commit
/// that changes the file, and shows there again after a restart, where the comments list selects its lines.
#[tokio::test(flavor = "multi_thread")]
async fn a_comment_on_lines_of_the_combined_diff_anchors_to_the_version_shown_and_survives_a_restart() {
    let repo = added_then_removed();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    app.keys([
        // Select both commits.
        "zg", "<esc>", "vj", "<esc>", // Enter the second hunk of their file `f`, which changes `l18`.
        "ll", "j",
    ])
    .await;
    app.write_comment("Why Y18?").await;
    let shows_inline = |app: &TestApp| {
        app.diff_pane().lines().any(|line| {
            matches!(line.item, DiffItem::Comment { comment, .. } if comment.comment.body.as_ref() == "Why Y18?")
        })
    };
    assert!(shows_inline(&app));

    let mut app = app.restart(repo.root(), state_dir.path()).await;
    app.wait_until_state(shows_inline).await;
    assert_eq!(app.files_pane().header().shown.map(|shown| shown.count), Some(2));
    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("f")),
            PathStep::Hunk { index: 1, count: 2 },
        ]
    );

    // The comments list selects the commented lines in the range again, from another commit.
    app.keys(["Hjsc"]).await;
    assert_eq!(app.files_pane().header().shown.map(|shown| shown.count), Some(2));
    assert_matches!(
        app.selection().head.after_commit(),
        [
            PathStep::File(path),
            PathStep::Hunk { index: 1, count: 2 },
            PathStep::Line { .. }
        ] if path.as_ref() == "f"
    );

    // The exported heading names the hunk's lines in the combined diff, after the newer commit removed `tmp`.
    app.keys(["%y"]).await;
    let yanked = app.yanked().join("");
    assert!(
        yanked.contains("(2 commits)") && yanked.contains("## f:15-20\n") && yanked.contains("Why Y18?"),
        "{yanked}"
    );
}

/// A comment on a file of the combined diff belongs to the range of commits: it shows in that diff and in the combined
/// diff of a larger range, but not in the diff of one commit of the range, and it stays on the range after a restart,
/// where the comments list selects the range.
#[tokio::test(flavor = "multi_thread")]
async fn a_comment_on_a_file_of_the_combined_diff_belongs_to_the_range() {
    let (repo, [_, middle_short, newest_short]) = three_commits();
    let middle = repo.find("middle").change_id();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    let shows_in_files = |app: &TestApp| {
        app.files_pane()
            .lines()
            .any(|line| matches!(line, FilesLine::Comment { comment, .. } if comment.comment.body.as_ref() == "Why m?"))
    };

    // The newest and the middle commit, then the file `m`.
    app.keys(["zg<esc>vj<esc>l"]).await;
    app.write_comment("Why m?").await;
    assert!(shows_in_files(&app));

    // All three commits.
    app.keys(["h%"]).await;
    assert_eq!(app.files_pane().header().shown.map(|shown| shown.count), Some(3));
    assert!(shows_in_files(&app));

    // The middle commit, which changes `m`, alone.
    app.keys(["zg<esc>j"]).await;
    assert_eq!(app.selection().head.commit(), Some(&middle));
    assert!(!shows_in_files(&app));

    // The comments list selects the comment's range.
    let mut app = app.restart(repo.root(), state_dir.path()).await;
    app.keys(["sc"]).await;
    assert_eq!(app.files_pane().header().shown.map(|shown| shown.count), Some(2));
    assert!(shows_in_files(&app));
    let rows = app.list_panel().lines().map(|line| line.row.plain_text()).collect_vec();
    assert!(
        rows.iter()
            .any(|row| row.starts_with(&format!("{middle_short}..{newest_short}")) && row.contains("Why m?")),
        "{rows:?}"
    );
}

/// When the agent abandons an end of a comment's range, the end steps inward to the nearest commit of the range that is
/// left, as an end of the selection does, and the comment stays on the commits that are left.
#[tokio::test(flavor = "multi_thread")]
async fn an_abandoned_end_of_a_comment_s_range_steps_inward() {
    let (mut repo, [oldest_short, middle_short, _]) = three_commits();
    repo.edit(&repo.find("middle"));
    let mut app = TestApp::launch(repo.root()).await;

    // A comment on all three commits.
    app.keys(["zg<esc>vjj<esc>"]).await;
    app.write_comment("Why?").await;

    repo.abandon(&repo.find("newest"));
    app.wait_until_state(|app| app.commit_progress("newest").is_none())
        .await;
    app.keys(["sc"]).await;

    let rows = app.list_panel().lines().map(|line| line.row.plain_text()).collect_vec();
    assert!(
        rows.iter()
            .any(|row| row.starts_with(&format!("{oldest_short}..{middle_short}"))),
        "{rows:?}"
    );
}

/// A working-copy fix changes the comment's status while its source commit still shows the original lines.
#[tokio::test(flavor = "multi_thread")]
async fn a_working_copy_fix_makes_the_comment_on_an_older_commit_outdated() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[]);
    repo.set_trunk(&trunk);
    let source = repo.commit(&[&trunk], "source", &[("f", Some("original\n"))]);
    let head = repo.commit(&[&source], "working copy", &[]);
    repo.edit(&head);
    let mut app = TestApp::launch(repo.root()).await;

    app.keys(["jljl"]).await;
    app.write_comment("Replace this value.").await;
    assert!(!app.comments().next().unwrap().is_outdated);

    repo.write("f", "inserted\noriginal\n");
    app.wait_until_state(|app| {
        app.commit_progress("working copy")
            .is_some_and(|progress| progress.total() > 1)
    })
    .await;
    app.settle().await;
    assert!(!app.comments().next().unwrap().is_outdated);

    repo.write("f", "replacement\n");
    let is_head_check = |event: &Event| matches!(event, Event::CommentHeadChecked { .. });
    let held = app.hold_events(is_head_check, is_head_check).await;
    assert!(app.diff_texts().iter().any(|line| line.text == "original"));
    for key in ['s', 'c', 'y'] {
        app.key_ahead(crate::tests::KeyCode::Char(key));
    }
    assert!(app.yanked().is_empty());
    for event in held {
        app.handle(event);
    }
    app.settle().await;
    assert!(app.comments().next().unwrap().is_outdated);
    let yanked = app.yanked().last().unwrap();
    assert!(yanked.contains("f (outdated, originally line 1)"), "{yanked}");
    assert!(yanked.contains("> original"), "{yanked}");

    repo.write("f", "original\n");
    app.wait_until_state(|app| app.comments().any(|comment| !comment.is_outdated))
        .await;
    assert!(app.comments().next().unwrap().comment.yanked);
}

/// The editor warns when a later commit already replaced one of the selected hunks.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_comment_can_have_one_target_already_outdated_at_the_head() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[]);
    repo.set_trunk(&trunk);
    let source = repo.commit(&[&trunk], "source", &[("a", Some("first\n")), ("b", Some("second\n"))]);
    let head = repo.commit(&[&source], "head", &[("b", Some("replacement\n"))]);
    repo.edit(&head);
    let mut app = TestApp::launch(repo.root()).await;

    app.keys(["jljvjlvjjcc"]).await;
    assert_eq!(
        app.comment_editor().expect("the comment editor is open").place,
        "2 locations"
    );
    app.wait_until_state(|app| {
        app.comment_editor()
            .is_some_and(|editor| editor.outdated_count(&app.session.app) == 1)
    })
    .await;
    app.resize(80, 26);
    let screen = app.screen().to_string();
    assert!(
        screen
            .lines()
            .any(|row| row.contains("Comment") && row.contains("Outdated")),
        "{screen}"
    );
    app.type_text("These outputs should agree.").await;
    app.keys(["<enter>scy"]).await;
    assert_eq!(
        app.session
            .app
            .comment_outdated_count(app.comments().next().unwrap().comment.id),
        1
    );
    let yanked = app.yanked().last().unwrap();
    assert!(yanked.contains("- a:1"), "{yanked}");
    assert!(yanked.contains("- b (outdated, originally line 1)"), "{yanked}");
    assert_eq!(yanked.matches("These outputs should agree.").count(), 1);
}

/// Rename tracking uses the source tree when the base's file differs too much to recognize the move.
#[rstest]
#[case::similar(ten_lines("f"))]
#[case::different("an unrelated file\n".to_owned())]
#[tokio::test(flavor = "multi_thread")]
async fn a_live_rename_at_the_head_keeps_the_comment_current(#[case] before: String) {
    let mut repo = TestRepo::init();
    let after = ten_lines("f").replace("line 1 of f", "edited line 1");
    let trunk = repo.commit(&[], "trunk", &[("f", Some(&before))]);
    repo.set_trunk(&trunk);
    let source = repo.commit(&[&trunk], "source", &[("f", Some(&after))]);
    let head = repo.commit(&[&source], "head", &[]);
    repo.edit(&head);
    let mut app = TestApp::launch(repo.root()).await;

    app.keys(["jljl"]).await;
    app.write_comment("Keep this wording.").await;
    std::fs::rename(repo.root().join("f"), repo.root().join("g")).unwrap();
    app.wait_for_event(|event| matches!(event, Event::CommentHeadChecked { .. }))
        .await;
    app.settle().await;
    app.keys(["scy"]).await;
    let yanked = app.yanked().last().unwrap();
    assert!(yanked.contains("## g:1"), "{yanked}");
    assert!(!app.comments().next().unwrap().is_outdated);
}

/// The stored comment anchors survive a squash and visiting both sides of a fix through jj's operation graph.
#[tokio::test(flavor = "multi_thread")]
async fn a_shared_comment_is_reconciled_after_undo_redo_squash_and_restart() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[]);
    repo.set_trunk(&trunk);
    let source = repo.commit(&[&trunk], "source", &[("a", Some("first\n")), ("b", Some("second\n"))]);
    let head = repo.commit(&[&source], "head", &[]);
    repo.edit(&head);
    let state = TempDir::new().unwrap();
    let mut app = TestApp::launch_in(repo.root(), state.path()).await;

    app.keys(["jljvjlvjj"]).await;
    app.write_comment("These outputs should agree.").await;
    app.keys(["scy<esc>"]).await;
    let id = app.comments().next().unwrap().comment.id;
    let count = |app: &TestApp| app.state().comment_outdated_count(id);
    assert_eq!(count(&app), 0);
    let written = TestApp::saved_comments(state.path()).await;

    repo.rewrite(&head, &[("b", Some("first\n"))]);
    app.wait_until_state(|app| count(app) == 1).await;

    repo.undo();
    app.wait_until_state(|app| count(app) == 0).await;
    app = app.restart(repo.root(), state.path()).await;
    assert_eq!(count(&app), 0);
    assert_eq!(app.comments().next().unwrap().comment.id, id);

    // Undoing the previous undo restores the operation that fixed the file.
    repo.undo();
    app.wait_until_state(|app| count(app) == 1).await;
    repo.squash(&[&repo.find("head")], &repo.find("source"));
    app.wait_until_state(|app| app.commit_progress("head").is_none() && count(app) == 1)
        .await;

    app = app.restart(repo.root(), state.path()).await;
    assert_eq!(count(&app), 1);
    assert!(
        app.comments()
            .any(|model| model.comment.id == id && model.comment.yanked)
    );
    assert_eq!(TestApp::saved_comments(state.path()).await, written);
}

/// Moving a file's edits into another commit leaves the comment available even without its original inline row.
#[tokio::test(flavor = "multi_thread")]
async fn a_comment_stays_in_the_list_when_its_file_moves_to_another_commit() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[]);
    repo.set_trunk(&trunk);
    let source = repo.commit(&[&trunk], "source", &[("f", Some("first\n")), ("g", Some("second\n"))]);
    let head = repo.commit(&[&source], "head", &[]);
    repo.edit(&head);
    let mut app = TestApp::launch(repo.root()).await;

    app.keys(["jljl"]).await;
    app.write_comment("Explain this value.").await;
    let id = app.comments().next().unwrap().comment.id;

    // Move the file's addition from the source commit to its child, keeping both changes.
    repo.rewrite(&source, &[("f", None)]);
    repo.rewrite(&repo.find("head"), &[("f", Some("first\n"))]);
    app.wait_until_state(|app| {
        app.commit_progress("head")
            .is_some_and(|progress| progress.total() == 2)
    })
    .await;
    app.settle().await;

    assert_eq!(app.comments().next().unwrap().comment.id, id);
    assert!(!app.comments().next().unwrap().is_outdated);
    app.keys(["scy"]).await;
    assert!(app.yanked().last().unwrap().contains("## f:1"));
}
