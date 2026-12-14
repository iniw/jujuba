use std::assert_matches;

use crossterm::event::KeyCode;
use itertools::Itertools as _;
use keymap::ListKind;
use model::RepoPath;
use ratatui::layout::Position;
use repo_fixture::TestRepo;
use review::{CommentTarget, Progress};
use rstest::rstest;

use super::{TestApp, support::*};
use crate::{
    Focused, HunkRef, Info, ListItem, Notice, Pane, ReviewTarget,
    models::{FilesLine, PaneModel, PathStep, StackLine},
};

#[tokio::test(flavor = "multi_thread")]
async fn the_unreviewed_list_shows_its_item_complete_in_every_pane_and_r_goes_through_it_in_review_order() {
    let repo = rust_stack();
    let mut app = TestApp::launch(repo.root()).await;
    let mut regressions = Vec::new();

    // The first items are the description and the hunk of the oldest commit, far below the newest, which the tree
    // selects.
    for code in [KeyCode::Char('s'), KeyCode::Char('r')] {
        app.press_checking_frames(code, &mut regressions).await;
    }

    assert_eq!(
        app.selection().head.after_commit(),
        [PathStep::Description, PathStep::Hunk { index: 0, count: 1 }]
    );
    let header = app.list_panel().header();
    assert_eq!(
        (header.kind, header.head, header.len),
        (ListKind::Unreviewed, Some(0), 24)
    );
    app.press_checking_frames(KeyCode::Char('r'), &mut regressions).await;
    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("src/c00.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );
    assert!(app.diff_shows_file("src/c00.rs"));
    assert!(app.diff_texts().iter().any(|line| line.text == "fn c00_0() {}"));
    assert!(app.stack_pane().lines().any(|line| {
        matches!(
            line,
            StackLine::Commit { title: "commit 00", state, .. } if state.is_selected
        )
    }));

    // `r` marks the item and shows the next one in its place: the description and then the hunk of the next newer
    // commit. `j` and `k` move between the items.
    for (code, expected) in [
        (KeyCode::Char('r'), PathStep::Description),
        (KeyCode::Char('r'), PathStep::File(RepoPath::new("src/c01.rs"))),
        (KeyCode::Char('r'), PathStep::Description),
        (KeyCode::Char('r'), PathStep::File(RepoPath::new("src/c02.rs"))),
        (KeyCode::Char('j'), PathStep::Description),
        (KeyCode::Char('k'), PathStep::File(RepoPath::new("src/c02.rs"))),
    ] {
        app.press_checking_frames(code, &mut regressions).await;
        assert_eq!(
            app.selection().head.after_commit(),
            [expected, PathStep::Hunk { index: 0, count: 1 }],
            "after {code:?}"
        );
    }

    // `enter` goes to the items: the tree selects the item, and the panes stay, so `j` goes on from there.
    let before_diff_first = app.diff_pane().frame().first;
    app.press_checking_frames(KeyCode::Enter, &mut regressions).await;
    assert_eq!(app.diff_pane().frame().first, before_diff_first);
    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("src/c02.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );
    assert_eq!(app.selection().focused, Focused::Pane(Pane::Diff));
    app.keys(["hhj"]).await;
    assert!(app.stack_pane().lines().any(|line| {
        matches!(
            line,
            StackLine::Commit { title: "commit 01", state, .. } if state.is_selected
        )
    }));

    assert!(
        regressions.is_empty(),
        "{} frames less complete than the one before:\n{}",
        regressions.len(),
        regressions.join("\n")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_unreviewed_list_takes_new_hunks_in_review_order_and_keeps_its_item() {
    let repo = rust_stack();
    let mut app = TestApp::launch(repo.root()).await;
    // The hunk of the second commit, after the description and the hunk of the first and its own description.
    app.keys(["srjjj"]).await;
    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("src/c01.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );

    // The agent adds a file to the working-copy commit, the newest, whose hunk comes last in review order.
    repo.write("src/new.rs", "fn new() {}\n");
    app.wait_until_state(|app| app.commit_progress("commit 11") == Some(Progress::known(0, 3)))
        .await;
    app.settle().await;
    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("src/c01.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );

    app.keys(["ze<esc>"]).await;
    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("src/new.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );
    app.keys(["k"]).await;
    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("src/c11.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );
}

/// A list without items opens as any list does: it takes the keys, and the list panel shows it. So `s/` before any
/// search opens the search list rather than the search prompt.
#[rstest]
#[case::comments("sc", ListKind::Comments)]
#[case::search_before_any_search("s/", ListKind::Search)]
#[tokio::test(flavor = "multi_thread")]
async fn a_list_without_items_opens(#[case] keys: &str, #[case] kind: ListKind) {
    let repo = stack();
    let mut app = TestApp::launch(repo.root()).await;

    app.keys([keys]).await;

    let header = app.list_panel().header();
    assert_eq!(
        (header.kind, header.head, header.len, header.is_open),
        (kind, None, 0, true)
    );
    assert_eq!(app.selection().focused, Focused::Pane(Pane::List));
}

/// The panes show the item at the head of a list's cursor alone, and `r` marks every selected item, as `cy` and `cd`
/// act on every selected comment, and goes on to the item after them.
#[tokio::test(flavor = "multi_thread")]
async fn r_marks_the_selected_items_of_a_list_while_the_panes_show_its_head() {
    let repo = three_files();
    let mut app = TestApp::launch(repo.root()).await;

    // The hunks of `a.rs` and `b.rs`, after the commit's description.
    app.keys(["srjvj"]).await;
    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("b.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );
    let is_held = |expected: &str| {
        app.files_pane().lines().any(|line| {
            matches!(
                line,
                FilesLine::File { path, row, .. }
                    if path.as_ref() == expected && (row.state.is_selected || row.state.holds_position)
            )
        })
    };
    assert!(!is_held("a.rs") && is_held("b.rs"));
    assert!(!app.diff_shows_file("a.rs") && app.diff_shows_file("b.rs"));

    app.keys(["r"]).await;

    let header = app.list_panel().header();
    assert_eq!(
        (header.kind, header.head, header.len),
        (ListKind::Unreviewed, Some(1), 2)
    );
    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("c.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );
}

/// `k` in a list without items keeps its cursor where the list was left, for the items that may come back.
#[tokio::test(flavor = "multi_thread")]
async fn k_in_a_list_without_items_that_was_left_on_its_third_item_moves_nothing() {
    let repo = two_files();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys([
        // Open the unreviewed list, move to its third item, and leave the list there.
        "sr", "jj", "<enter>", // Review the whole commit from the stack pane, so nothing is left.
        "H", "r", // Reopen the unreviewed list and move up.
        "sr", "k",
    ])
    .await;

    let header = app.list_panel().header();
    assert_eq!((header.kind, header.head, header.len), (ListKind::Unreviewed, None, 0));
}

/// A list under another list reads the items as they are when `esc` goes back to it, so `r` in the search list over the
/// unreviewed list takes the marked hunk out of the unreviewed list too, whose cursor goes on to the next item.
#[tokio::test(flavor = "multi_thread")]
async fn esc_returns_to_the_unreviewed_list_without_the_item_that_r_marked_in_the_list_over_it() {
    let repo = two_files();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys([
        // Open the unreviewed list on the hunk of `a.rs`.
        "sr", "j", // Search for its row by regex.
        "/", "a\\.rs", "<enter>", // Mark it reviewed and return to the unreviewed list.
        "r", "<esc>",
    ])
    .await;

    let header = app.list_panel().header();
    assert_eq!(
        (header.kind, header.head, header.len),
        (ListKind::Unreviewed, Some(1), 2)
    );
    assert_matches!(
        app.list_panel().line(1).map(|line| line.item),
        Some(ListItem::Unreviewed {
            target: ReviewTarget::Hunk(HunkRef { path, .. }),
            ..
        }) if path.as_ref() == "b.rs"
    );
}

/// The comments list under another list keeps its cursor on its comments when they change, so `cd` after `esc` deletes
/// the comment that the list shows at its cursor.
#[tokio::test(flavor = "multi_thread")]
async fn cd_after_esc_deletes_the_comment_at_the_cursor_of_a_comments_list_whose_comments_changed() {
    let mut repo = stack();
    let second = repo.working_copy();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["ljl"]).await;
    app.write_comment("On c.").await;
    app.keys(["Hjljl"]).await;
    app.write_comment("On b.").await;
    // The list's cursor is on its second comment, and the agent abandons the commit of the first.
    app.keys(["scjsr"]).await;
    repo.abandon(&second);
    app.wait_until_state(|app| app.commit_progress("second: add c").is_none())
        .await;
    app.keys(["<esc>"]).await;
    let header = app.list_panel().header();
    assert_eq!((header.kind, header.head, header.len), (ListKind::Comments, Some(0), 1));

    app.keys(["cd"]).await;

    let header = app.list_panel().header();
    assert_eq!((header.kind, header.head, header.len), (ListKind::Comments, None, 0));
}

/// The comments list counts the comments in view, which leave out a comment on a commit that left the stack, and `cd`
/// deletes each of them.
#[tokio::test(flavor = "multi_thread")]
async fn the_comments_list_counts_and_deletes_the_comments_in_view() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[]);
    repo.set_trunk(&trunk);
    let first = repo.commit(&[&trunk], "first", &[("a.rs", Some("fn a() {}\n"))]);
    let second = repo.commit(&[&first], "second", &[("b.rs", Some("fn b() {}\n"))]);
    repo.edit(&second);
    let mut app = TestApp::launch(repo.root()).await;
    // A comment on the hunk of each commit, and one on the second commit.
    app.keys(["kljl"]).await;
    app.write_comment("On b.").await;
    app.keys(["H"]).await;
    app.write_comment("On the second.").await;
    app.keys(["jljl"]).await;
    app.write_comment("On a.").await;
    app.keys(["H"]).await;
    repo.abandon(&first);
    app.wait_until_state(|app| app.commit_progress("first").is_none()).await;
    app.keys(["sc"]).await;

    for count in [2, 1] {
        let panel = app.list_panel();
        assert_eq!((panel.header().len, panel.len()), (count, count));
        app.keys(["cd"]).await;
    }

    let header = app.list_panel().header();
    assert_eq!((header.kind, header.head, header.len), (ListKind::Comments, None, 0));
}

/// `u` in a list that opened over another list opens the list of the undone action alone, whose cursor then takes the
/// keys.
#[tokio::test(flavor = "multi_thread")]
async fn u_in_a_list_over_another_list_leaves_the_keys_to_the_list_of_the_undone_action() {
    let repo = two_files();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["ljll"]).await;
    app.write_comment("Keep me.").await;
    app.keys(["srsccduj"]).await;

    assert_eq!(app.selection().focused, Focused::Pane(Pane::List));
    assert_eq!(app.list_panel().header().kind, ListKind::Comments);
    assert_matches!(app.notice(), Some(Notice::Info(Info::Wrapped("list"))));
}

/// `u` after `r` on several items of a list selects them all again, so that `r` marks them all again.
#[tokio::test(flavor = "multi_thread")]
async fn u_after_r_on_several_items_of_a_list_selects_them_again() {
    let repo = two_files();
    let mut app = TestApp::launch(repo.root()).await;
    // The commit's description and the hunk of `a.rs`.
    app.keys(["srvjrur"]).await;

    let header = app.list_panel().header();
    assert_eq!(
        (header.kind, header.head, header.len),
        (ListKind::Unreviewed, Some(0), 1)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_unreviewed_list_shows_each_commit_s_description_then_file_hunks() {
    let repo = stack();
    let mut app = TestApp::launch(repo.root()).await;

    // Review order: the oldest commit's description and hunk, then the newer commit's.
    app.keys(["sr"]).await;
    let places = app
        .list_panel()
        .lines()
        .map(|line| match line.item {
            ListItem::Unreviewed {
                target: ReviewTarget::Description(_),
                ..
            } => "description".to_owned(),
            ListItem::Unreviewed {
                target: ReviewTarget::Hunk(HunkRef { path, .. }),
                ..
            } => path.to_string(),
            other => panic!("unexpected item {other:?}"),
        })
        .collect_vec();
    assert_eq!(places, ["description", "src/lib.rs", "description", "src/c.rs"]);
    assert_eq!(
        app.selection().head.after_commit(),
        [PathStep::Description, PathStep::Hunk { index: 0, count: 1 }]
    );

    // `cc` comments on the description, which the list selected, once the list is left.
    app.keys(["<enter>"]).await;
    app.write_comment("Say why.").await;
    assert!(app.comments().any(|model| {
        matches!(model.comment.targets.first(), CommentTarget::Description { .. })
            && model.comment.body.as_ref() == "Say why."
    }));

    // `r` marks the description, and the list goes on to the hunk after it.
    app.keys(["srr"]).await;
    assert_eq!(app.commit_progress("first: add b"), Some(Progress::known(1, 2)));
    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("src/lib.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );
    let header = app.list_panel().header();
    assert_eq!(
        (header.kind, header.head, header.len),
        (ListKind::Unreviewed, Some(0), 3)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rewritten_description_returns_to_the_unreviewed_list() {
    let mut repo = two_files();
    let commit = repo.working_copy();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["srrrr"]).await;
    assert_eq!(app.commit_progress("two files"), Some(Progress::known(3, 3)));

    let described = repo.describe(&commit, "two files, described");
    repo.edit(&described);
    app.wait_until_state(|app| matches!(app.notice(), Some(Notice::Info(Info::Unreviewed(_)))))
        .await;
    let notice = app.notice().unwrap().to_string();
    assert!(notice.contains("`sr`"), "{notice}");
    app.settle().await;

    app.keys(["sr"]).await;
    assert_eq!(
        app.selection().head.after_commit(),
        [PathStep::Description, PathStep::Hunk { index: 0, count: 1 }]
    );
    assert_eq!(app.commit_progress("two files, described"), Some(Progress::known(2, 3)));
    let header = app.list_panel().header();
    assert_eq!(
        (header.kind, header.head, header.len),
        (ListKind::Unreviewed, Some(0), 1)
    );
}

/// The wheel does what `j` and `k` do, so with a list open it moves the list's cursor.
#[tokio::test(flavor = "multi_thread")]
async fn the_wheel_moves_a_list_s_cursor() {
    let repo = stack();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["sr"]).await;
    let first = app.list_panel().header().head;
    let body = app.diff_pane().frame().body;
    let pane = Position::new(body.x, body.y + 2);

    app.wheel(pane, true).await;
    let second = app.list_panel().header().head;
    app.wheel(pane, false).await;

    assert_eq!(first, Some(0));
    assert_eq!(second, Some(1));
    assert_eq!(app.list_panel().header().head, first);
}

/// `r` on items of a list in several commits marks each of them in its own commit, and nothing between them.
#[tokio::test(flavor = "multi_thread")]
async fn r_on_items_in_several_commits_marks_each_of_them() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[("f", Some(&numbered_lines(1..=40, &[])))]);
    repo.set_trunk(&trunk);
    // Each commit changes two lines of `f`, far enough apart that each change is a hunk of its own.
    let first = repo.commit(&[&trunk], "first", &[("f", Some(&numbered_lines(1..=40, &[2, 22])))]);
    let second = repo.commit(
        &[&first],
        "second",
        &[("f", Some(&numbered_lines(1..=40, &[2, 12, 22, 32])))],
    );
    repo.edit(&second);
    let mut app = TestApp::launch(repo.root()).await;

    // In review order, the items are the description of the first commit, its hunks of `line 2` and `line 22`, and
    // then the description of the second commit and its hunks of `line 12` and `line 32`. These are the hunk of
    // `line 22`, the second description and the hunk of `line 12`.
    app.keys(["srzg<esc>jjvjjr"]).await;

    assert_eq!(app.commit_progress("first"), Some(Progress::known(1, 3)));
    assert_eq!(app.commit_progress("second"), Some(Progress::known(2, 3)));
}

/// `esc` in the last open list gives the keys to the pane of the item at the list's cursor, as `enter` does, rather
/// than to the pane that had them, and leaves the selection on the item, which the list panel keeps showing. The list
/// opens again on that item, so it selects what it selected before.
#[tokio::test(flavor = "multi_thread")]
async fn esc_in_the_last_list_goes_to_the_item_s_pane_and_keeps_the_item_selected() {
    let repo = stack();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["l", "sr", "j"]).await;
    let item = app.selection();

    app.keys(["<esc>"]).await;

    let after = app.selection();
    assert_eq!(
        (after.focused, &after.position),
        (Focused::Pane(Pane::Diff), &item.position)
    );
    let header = app.list_panel().header();
    assert_eq!((header.kind, header.is_open), (ListKind::Unreviewed, false));

    app.keys(["sr"]).await;
    assert_eq!(app.selection(), item);
}

/// A list over another list of its kind moves the place that both share, and `esc` back to the outer list leaves it on
/// that place alone, rather than on every item between its old anchor and the place, so that `r` marks one item.
#[tokio::test(flavor = "multi_thread")]
async fn esc_to_an_outer_list_of_the_same_kind_selects_only_the_item_at_its_place() {
    let repo = three_files();
    let mut app = TestApp::launch(repo.root()).await;

    app.keys(["sr", "sc", "sr", "jj", "<esc>", "<esc>"]).await;

    let selected = app
        .list_panel()
        .lines()
        .positions(|line| line.is_selected)
        .collect_vec();
    assert_eq!(selected, [2]);
    app.keys(["r"]).await;
    assert_eq!(app.list_panel().header().len, 3);
}

/// A list that opened without items selects its first item when the item arrives.
#[tokio::test(flavor = "multi_thread")]
async fn a_list_that_opened_without_items_selects_the_first_item_that_arrives() {
    let repo = one_file("a.rs", "fn a() {}\n");
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["r", "sr"]).await;
    assert_eq!(app.list_panel().header().len, 0);

    repo.write("b.rs", "fn b() {}\n");
    app.wait_until_state(|app| app.list_panel().header().len > 0).await;
    app.settle().await;

    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("b.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );
}
