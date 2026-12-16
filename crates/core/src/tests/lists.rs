use std::assert_matches;

use itertools::Itertools as _;
use jujuba_keymap::ListKind;
use jujuba_model::RepoPath;
use jujuba_repo_fixture::TestRepo;
use jujuba_review::{CommentTarget, Progress};
use ratatui::layout::Position;
use rstest::rstest;

use super::{TestApp, support::*};
use crate::{
    app::{Focused, Info, ListItem, Notice, Pane, PathStep, ReviewTarget, lists::HunkRef, notice::Emptied},
    view::panes::PaneModel,
};

#[tokio::test(flavor = "multi_thread")]
async fn the_unreviewed_list_shows_its_item_complete_in_every_pane_and_r_goes_through_it_in_review_order() {
    let repo = rust_stack();
    let [commit_00, commit_01] = ["commit 00", "commit 01"].map(|title| repo.find(title).change_id());
    let mut app = TestApp::launch(repo.root()).await;
    let mut regressions = Vec::new();

    // The first items are the description and the hunk of the oldest commit, far below the newest, which the tree
    // selects.
    for key in ["s", "r"] {
        app.press_checking_frames(key, &mut regressions).await;
    }

    assert_eq!(
        app.head_path().steps,
        [PathStep::Description, PathStep::Hunk { index: 0, count: 1 }]
    );
    let list = app.list();
    assert_eq!(
        (list.kind, list.head, list.items.len()),
        (ListKind::Unreviewed, Some(0), 24)
    );
    app.press_checking_frames("r", &mut regressions).await;
    assert_eq!(
        app.head_path().steps,
        [
            PathStep::File(RepoPath::new("src/c00.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );
    assert!(app.diff_shows_file("src/c00.rs"));
    assert!(app.diff_rows().iter().any(|line| line.text == "fn c00_0() {}"));
    assert_eq!(
        app.head_path().commit.as_ref().map(|commit| &commit.id),
        Some(&commit_00)
    );

    // `r` marks the item and shows the next one in its place: the description and then the hunk of the next newer
    // commit. `j` and `k` move between the items.
    for (key, expected) in [
        ("r", PathStep::Description),
        ("r", PathStep::File(RepoPath::new("src/c01.rs"))),
        ("r", PathStep::Description),
        ("r", PathStep::File(RepoPath::new("src/c02.rs"))),
        ("j", PathStep::Description),
        ("k", PathStep::File(RepoPath::new("src/c02.rs"))),
    ] {
        app.press_checking_frames(key, &mut regressions).await;
        assert_eq!(
            app.head_path().steps,
            [expected, PathStep::Hunk { index: 0, count: 1 }],
            "after {key:?}"
        );
    }

    // `enter` goes to the items: the tree selects the item, and the panes stay, so `j` goes on from there.
    let before_diff_first = app.diff_pane().frame().first;
    app.press_checking_frames("<enter>", &mut regressions).await;
    assert_eq!(app.diff_pane().frame().first, before_diff_first);
    assert_eq!(
        app.head_path().steps,
        [
            PathStep::File(RepoPath::new("src/c02.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );
    assert_eq!(app.focused(), Focused::Pane(Pane::Diff));
    app.keys(["hhj"]).await;
    assert_eq!(
        app.head_path().commit.as_ref().map(|commit| &commit.id),
        Some(&commit_01)
    );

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
        app.head_path().steps,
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
        app.head_path().steps,
        [
            PathStep::File(RepoPath::new("src/c01.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );

    app.keys(["ze<esc>"]).await;
    assert_eq!(
        app.head_path().steps,
        [
            PathStep::File(RepoPath::new("src/new.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );
    app.keys(["k"]).await;
    assert_eq!(
        app.head_path().steps,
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

    let list = app.list();
    assert_eq!(
        (list.kind, list.head, list.selected, list.items.len()),
        (kind, None, Some(0..0), 0)
    );
    assert_eq!(app.focused(), Focused::Pane(Pane::List));
}

/// The panes show the item at the head of a list's cursor alone, and `r` marks every selected item, as `cy` and `cd`
/// act on every selected comment, and goes on to the item after them.
#[tokio::test(flavor = "multi_thread")]
async fn r_marks_the_selected_items_of_a_list_while_the_panes_show_its_head() {
    let repo = three_files();
    let mut app = TestApp::launch(repo.root()).await;

    // The hunks of `a.rs` and `b.rs`, after the commit's description.
    app.keys(["srjvj"]).await;
    let head = app.head_path();
    assert_eq!(
        head.steps,
        [
            PathStep::File(RepoPath::new("b.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );
    assert_eq!(app.anchor_path(), head);
    assert_eq!(app.position_path(), head);
    assert!(!app.diff_shows_file("a.rs") && app.diff_shows_file("b.rs"));

    app.keys(["r"]).await;

    let list = app.list();
    assert_eq!(
        (list.kind, list.head, list.items.len()),
        (ListKind::Unreviewed, Some(1), 2)
    );
    assert_eq!(
        app.head_path().steps,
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

    let list = app.list();
    assert_eq!(
        (list.kind, list.head, list.items.len()),
        (ListKind::Unreviewed, None, 0)
    );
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

    let list = app.list();
    assert_eq!(
        (list.kind, list.head, list.items.len()),
        (ListKind::Unreviewed, Some(1), 2)
    );
    assert_matches!(
        app.list().items.get(1),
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
    let first = repo.find("first: add b");
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["ljl", "cc", "On b.", "<enter>", "Hkljl", "cc", "On c.", "<enter>"])
        .await;
    // The list's cursor is on its second comment, and the agent abandons the commit of the first.
    app.keys(["scjsr"]).await;
    repo.abandon(&first);
    app.wait_until_state(|app| app.commit_progress("first: add b").is_none())
        .await;
    app.keys(["<esc>"]).await;
    let list = app.list();
    assert_eq!(
        (list.kind, list.head, list.items.len()),
        (ListKind::Comments, Some(0), 1)
    );

    app.keys(["cd"]).await;

    let list = app.list();
    assert_eq!((list.kind, list.head, list.items.len()), (ListKind::Comments, None, 0));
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
    app.keys([
        "kljl",
        "cc",
        "On b.",
        "<enter>",
        "H",
        "cc",
        "On the second.",
        "<enter>",
        "jljl",
        "cc",
        "On a.",
        "<enter>",
        "H",
    ])
    .await;
    repo.abandon(&first);
    app.wait_until_state(|app| app.commit_progress("first").is_none()).await;
    app.keys(["sc"]).await;

    for count in [2, 1] {
        assert_eq!(app.list().items.len(), count);
        app.keys(["cd"]).await;
    }

    let list = app.list();
    assert_eq!((list.kind, list.head, list.items.len()), (ListKind::Comments, None, 0));
}

/// `u` in a list that opened over another list opens the list of the undone action alone, whose cursor then takes the
/// keys.
#[tokio::test(flavor = "multi_thread")]
async fn u_in_a_list_over_another_list_leaves_the_keys_to_the_list_of_the_undone_action() {
    let repo = two_files();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["ljll", "cc", "Keep me.", "<enter>", "srsccduj"]).await;

    assert_eq!(app.focused(), Focused::Pane(Pane::List));
    assert_eq!(app.list().kind, ListKind::Comments);
    assert_matches!(app.notice(), Some(Notice::Info(Info::Wrapped("list"))));
}

/// `u` after `r` on several items of a list selects them all again, so that `r` marks them all again.
#[tokio::test(flavor = "multi_thread")]
async fn u_after_r_on_several_items_of_a_list_selects_them_again() {
    let repo = two_files();
    let mut app = TestApp::launch(repo.root()).await;
    // The commit's description and the hunk of `a.rs`.
    app.keys(["srvjrur"]).await;

    let list = app.list();
    assert_eq!(
        (list.kind, list.head, list.items.len()),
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
        .list()
        .items
        .iter()
        .map(|item| match item {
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
        app.head_path().steps,
        [PathStep::Description, PathStep::Hunk { index: 0, count: 1 }]
    );

    // `cc` comments on the description, which the list selected, once the list is left.
    app.keys(["<enter>", "cc", "Say why.", "<enter>"]).await;
    assert!(app.comments().any(|model| {
        matches!(model.comment.targets.first(), CommentTarget::Description { .. })
            && model.comment.body.as_ref() == "Say why."
    }));

    // `r` marks the description, and the list goes on to the hunk after it.
    app.keys(["srr"]).await;
    assert_eq!(app.commit_progress("first: add b"), Some(Progress::known(1, 2)));
    assert_eq!(
        app.head_path().steps,
        [
            PathStep::File(RepoPath::new("src/lib.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );
    let list = app.list();
    assert_eq!(
        (list.kind, list.head, list.items.len()),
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
        app.head_path().steps,
        [PathStep::Description, PathStep::Hunk { index: 0, count: 1 }]
    );
    assert_eq!(app.commit_progress("two files, described"), Some(Progress::known(2, 3)));
    let list = app.list();
    assert_eq!(
        (list.kind, list.head, list.items.len()),
        (ListKind::Unreviewed, Some(0), 1)
    );
}

/// The wheel does what `j` and `k` do, so with a list open it moves the list's cursor.
#[tokio::test(flavor = "multi_thread")]
async fn the_wheel_moves_a_list_s_cursor() {
    let repo = stack();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["sr"]).await;
    let first = app.list().head;
    let body = app.diff_pane().frame().body;
    let pane = Position::new(body.x, body.y + 2);

    app.wheel(pane, true).await;
    let second = app.list().head;
    app.wheel(pane, false).await;

    assert_eq!(first, Some(0));
    assert_eq!(second, Some(1));
    assert_eq!(app.list().head, first);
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
    let item = app.selection_state();
    let item_position = app.position_path();

    app.keys(["<esc>"]).await;

    assert_eq!(
        (app.focused(), app.position_path()),
        (Focused::Pane(Pane::Diff), item_position)
    );
    let list = app.list();
    assert_eq!((list.kind, list.selected.is_some()), (ListKind::Unreviewed, false));

    app.keys(["sr"]).await;
    assert_eq!(app.selection_state(), item);
}

/// A list over another list of its kind moves the place that both share, and `esc` back to the outer list leaves it on
/// that place alone, rather than on every item between its old anchor and the place, so that `r` marks one item.
#[tokio::test(flavor = "multi_thread")]
async fn esc_to_an_outer_list_of_the_same_kind_selects_only_the_item_at_its_place() {
    let repo = three_files();
    let mut app = TestApp::launch(repo.root()).await;

    app.keys(["sr", "sc", "sr", "jj", "<esc>", "<esc>"]).await;

    assert_eq!(app.list().selected, Some(2..3));
    app.keys(["r"]).await;
    assert_eq!(app.list().items.len(), 3);
}

/// A list that opened without items selects its first item when the item arrives.
#[tokio::test(flavor = "multi_thread")]
async fn a_list_that_opened_without_items_selects_the_first_item_that_arrives() {
    let repo = one_file("a.rs", "fn a() {}\n");
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["r", "sr"]).await;
    assert_eq!(app.list().items.len(), 0);

    repo.write("b.rs", "fn b() {}\n");
    app.wait_until_state(|app| !app.list().items.is_empty()).await;
    app.settle().await;

    assert_eq!(
        app.head_path().steps,
        [
            PathStep::File(RepoPath::new("b.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );
}

/// Reloading to a shorter stack while the comments list is open places comments for the new stack before carrying the
/// list, whether the commented commit leaves the stack or shifts to a smaller index.
#[tokio::test(flavor = "multi_thread")]
async fn the_comments_list_survives_the_stack_shrinking_past_a_commented_commit() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[]);
    repo.set_trunk(&trunk);
    let first = repo.commit(&[&trunk], "first", &[("a.rs", Some("fn a() {}\n"))]);
    let second = repo.commit(&[&first], "second", &[("b.rs", Some("fn b() {}\n"))]);
    repo.edit(&second);
    let mut app = TestApp::launch(repo.root()).await;

    // Comment on the file in `first` (stack index 1) and open the comments list on it.
    app.keys(["ljl", "cc", "On a.", "<enter>", "sc"]).await;
    assert_eq!(app.list().items.len(), 1);

    // Move the working copy onto trunk, shrinking the stack from 2 commits to 1 (`jj new main`).
    let on_trunk = repo.commit(&[&trunk], "fresh", &[]);
    repo.edit(&on_trunk);
    app.wait_until_state(|app| app.state().commits().len() == 1).await;
    app.settle().await;

    let list = app.list();
    assert_eq!((list.kind, list.head, list.items.len()), (ListKind::Comments, None, 0));
    assert_matches!(app.notice(), Some(Notice::Info(Info::Emptied(Emptied::Comments))));

    // Return to the two-commit stack so the comment is back at index 1, then edit `first` and abandon `second` so
    // `first` shifts to index 0 of a 1-commit stack while the comments list is still open.
    repo.edit(&second);
    app.wait_until_state(|app| app.list().items.len() == 1).await;
    app.settle().await;

    repo.edit(&first);
    repo.abandon(&second);
    app.wait_until_state(|app| app.state().commits().len() == 1).await;
    app.settle().await;

    let list = app.list();
    assert_eq!(
        (list.kind, list.head, list.items.len()),
        (ListKind::Comments, Some(0), 1)
    );
    assert_eq!(
        app.head_path().commit.as_ref().map(|commit| &commit.id),
        Some(&first.change_id())
    );
}
