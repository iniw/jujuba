use std::assert_matches;

use itertools::Itertools as _;
use keymap::ListKind;
use model::RepoPath;
use repo_fixture::TestRepo;
use review::Progress;
use rstest::rstest;
use tempfile::TempDir;

use super::{TestApp, support::*};
use crate::{
    Focused, Info, Notice, Pane, Warning,
    models::{DiffItem, PaneModel, PathStep, RowSides, SideLine},
};

/// `r` deletes the sent comments under what it marks, also on a line of the hunk that it marks from another node of the
/// hunk, and leaves the open ones. `u` brings back the marks and the comments in one step, and `U` takes them again.
#[rstest]
#[case::line_in_the_tree("", Focused::Pane(Pane::Diff), "1 hunk", Progress::known(1, 3), false)]
#[case::hunk_in_the_tree("h", Focused::Pane(Pane::Diff), "1 hunk", Progress::known(1, 3), false)]
#[case::file_in_the_tree("hh", Focused::Pane(Pane::Files), "1 hunk", Progress::known(1, 3), false)]
#[case::commit_in_the_tree("hhh", Focused::Pane(Pane::Stack), "1 description and 2 hunks", Progress::known(3, 3), true)]
#[case::unreviewed_list("suj", Focused::Pane(Pane::List), "1 hunk", Progress::known(1, 3), false)]
#[tokio::test(flavor = "multi_thread")]
async fn r_deletes_the_sent_comments_under_what_it_marks(
    #[case] select: &str,
    #[case] focus: Focused,
    #[case] marked: &str,
    #[case] progress: Progress,
    #[case] emptied: bool,
) {
    let repo = two_files();
    let mut app = open_and_sent_comments(&repo).await;
    let summary = format!("marking {marked} reviewed and deleting 1 sent comment");
    let bodies = |app: &TestApp| app.comments().map(|model| model.comment.body.as_ref().to_owned()).collect_vec();

    app.keys([select, "r"]).await;
    assert_eq!(app.review_progress(), progress);
    assert_matches!(
        app.notice(),
        Some(Notice::Info(Info::DeletedSent { count: 1, emptied: got })) if *got == emptied
    );
    assert_eq!(app.selection().focused, focus);
    assert_eq!(bodies(&app), ["On the file."]);

    app.keys(["u"]).await;
    assert_matches!(app.notice(), Some(Notice::Info(Info::Undid(text))) if *text == summary);
    assert_eq!(app.review_progress(), Progress::known(0, 3));
    assert_eq!(bodies(&app), ["On the file.", "On the line."]);

    app.keys(["U"]).await;
    assert_matches!(app.notice(), Some(Notice::Info(Info::Redid(text))) if *text == summary);
    assert_eq!(app.review_progress(), progress);
    assert_eq!(bodies(&app), ["On the file."]);
}

/// On a hunk that a fold keeps reviewed, `r` unmarks the hunk and keeps the sent comment on its line, and `r` again
/// marks the hunk and deletes the comment. `u` brings the comment back.
#[tokio::test(flavor = "multi_thread")]
async fn r_on_a_hunk_that_a_fold_keeps_reviewed_deletes_the_sent_comments_when_it_marks() {
    let mut repo = series();
    let mut app = TestApp::launch(repo.root()).await;
    app.review_the_series().await;
    repo.squash(&[&repo.find("second"), &repo.find("third")], &repo.find("first"));
    app.wait_until_state(|app| app.commit_progress("third").is_none()).await;
    // From the first commit to the first line of the first hunk of `lib.rs`, past its description and `a.rs`.
    app.keys(["jljjll"]).await;
    app.write_comment("On the fold.").await;
    app.keys(["scy<esc>hr"]).await;
    assert_eq!(app.review_progress(), Progress::known(4, 5));
    assert!(app.comments().any(|model| model.comment.body.as_ref() == "On the fold." && model.comment.sent));

    app.keys(["r"]).await;
    assert_eq!(app.review_progress(), Progress::known(5, 5));
    assert_matches!(
        app.notice(),
        Some(Notice::Info(Info::DeletedSent { count: 1, emptied: true }))
    );
    assert_eq!(app.comments().count(), 0);

    app.keys(["u"]).await;
    assert_eq!(app.review_progress(), Progress::known(4, 5));
    assert!(app.comments().any(|model| model.comment.body.as_ref() == "On the fold." && model.comment.sent));
}

/// In the files pane of a range of several commits, `r` deletes the sent comments on the range that show under the
/// files that it marks.
#[tokio::test(flavor = "multi_thread")]
async fn r_in_a_range_deletes_the_sent_comments_on_the_range_under_what_it_marks() {
    let repo = stack();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["zg<esc>vze<esc>l"]).await;
    app.write_comment("On the file.").await;
    app.keys(["scy<esc>r"]).await;

    assert_matches!(app.notice(), Some(Notice::Info(Info::DeletedSent { count: 1, .. })));
    assert_eq!(app.comments().count(), 0);
}

/// `r` deletes no comment when it unmarks.
#[tokio::test(flavor = "multi_thread")]
async fn r_keeps_the_sent_comments_under_what_it_unmarks() {
    let repo = two_files();
    let mut app = TestApp::launch(repo.root()).await;
    // Marks `a.rs`, then comments on its line and sends the comment.
    app.keys(["ljrkll"]).await;
    app.write_comment("On the line.").await;
    app.keys(["scy<esc>"]).await;
    assert_eq!(app.review_progress(), Progress::known(1, 3));

    app.keys(["r"]).await;

    assert_eq!(app.review_progress(), Progress::known(0, 3));
    assert!(app.comments().any(|model| model.comment.body.as_ref() == "On the line." && model.comment.sent));
}

/// Opens `two_files` with an open comment on the file `a.rs` and a sent one on its line, and the selection on the line.
async fn open_and_sent_comments(repo: &TestRepo) -> TestApp {
    let mut app = TestApp::launch(repo.root()).await;
    // The comments list has the comment on the whole file first, and yanks the one on the line.
    app.keys(["lj"]).await;
    app.write_comment("On the file.").await;
    app.keys(["ll"]).await;
    app.write_comment("On the line.").await;
    app.keys(["scjy<esc>"]).await;
    assert!(app.comments().any(|model| model.comment.body.as_ref() == "On the line." && model.comment.sent));

    app
}

#[tokio::test(flavor = "multi_thread")]
async fn u_after_d_brings_the_comment_back_into_the_list_and_the_store() {
    let repo = two_files();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_in(repo.root(), state_dir.path()).await;
    app.keys(["ljll"]).await;
    app.write_comment("Keep me.").await;
    app.keys(["scyd"]).await;
    assert_eq!(app.list_panel().header().len, 0);

    // From the tree, `u` goes back to the comments list, on the comment.
    app.keys(["<esc>u"]).await;
    assert!(app.comments().any(|model| model.comment.body.as_ref() == "Keep me." && model.comment.sent));
    assert_eq!(app.selection().focused, Focused::Pane(Pane::List));
    assert_eq!(app.list_panel().header().kind, ListKind::Comments);
    assert_matches!(
        app.notice(),
        Some(Notice::Info(Info::Undid(summary))) if summary == "deleting 1 comment"
    );
    let app = app.restart(repo.root(), state_dir.path()).await;
    let header = app.list_panel().header();
    assert_eq!((header.kind, header.len), (ListKind::Comments, 1));
    assert!(app.comments().any(|model| model.comment.body.as_ref() == "Keep me." && model.comment.sent));
}

/// Whether the comment whose body is `body` is marked `is_next_deleted` in the diff pane.
fn is_next_deleted(app: &TestApp, body: &str) -> bool {
    app.diff_pane().lines().any(|line| {
        matches!(
            line.item,
            DiffItem::Comment { comment, .. } if comment.comment.body.as_ref() == body && comment.is_next_deleted
        )
    })
}

/// `cd` deletes the comment on the selection first, then those on the levels below it, and then those above it. So on
/// a hunk, it deletes the hunk's comment before the comment on a line of the hunk. On a line without a comment, it
/// deletes the comment on a token of the line before the comment on the line's hunk, which holds the line. The bar of
/// each comment is highlighted before the `cd` that deletes it.
#[rstest]
#[case::on_a_hunk("", "On a line.", ["On the hunk.", "On a line."])]
#[case::on_a_line("l", "On a token.", ["On a token.", "On the hunk."])]
#[tokio::test(flavor = "multi_thread")]
async fn cd_deletes_the_comments_on_the_selection_and_below_it_before_those_above_it(
    #[case] keys: &str,
    #[case] body: &str,
    #[case] order: [&str; 2],
) {
    let repo = one_file("f", &ten_lines("f"));
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["ljl"]).await;
    app.write_comment("On the hunk.").await;
    // The line 3, or with `keys`, its first token.
    app.keys(["ljj", keys]).await;
    app.write_comment(body).await;
    // The hunk, or the line.
    app.keys(["h"]).await;

    let [first, second] = order;
    assert!(is_next_deleted(&app, first) && !is_next_deleted(&app, second));
    app.keys(["cd"]).await;
    assert!(app.comments().all(|model| model.comment.body.as_ref() != first));
    assert!(app.comments().any(|model| model.comment.body.as_ref() == second));

    assert!(is_next_deleted(&app, second));
    app.keys(["cd"]).await;
    assert_eq!(app.comments().count(), 0);
}

/// The rows of the files pane are one level, so `cd` there deletes only a comment on the selected row: nothing on a
/// file whose line has a comment, although its folder has one, and on the folder, the folder's comment and not the
/// comment on a file under it. The diff pane shows the levels below, so `cd` on a hunk there leaves the comment on its
/// file.
#[tokio::test(flavor = "multi_thread")]
async fn cd_in_the_files_pane_deletes_only_the_comment_on_the_selected_row() {
    let repo = folders();
    let mut app = TestApp::launch(repo.root()).await;
    // The folder `a/`, the file `x.rs` in it, and the line of the file `y.rs` after it.
    app.keys(["ljjj"]).await;
    app.write_comment("On a.").await;
    app.keys(["j"]).await;
    app.write_comment("On x.").await;
    app.keys(["jll"]).await;
    app.write_comment("On y's line.").await;

    let bodies = |app: &TestApp| app.comments().map(|model| model.comment.body.as_ref().to_owned()).collect_vec();

    // The file `y.rs`.
    app.keys(["hhcd"]).await;
    assert_matches!(app.notice(), Some(Notice::Warning(Warning::NoComments)));
    assert_eq!(bodies(&app), ["On a.", "On x.", "On y's line."]);

    // The hunk of `x.rs`.
    app.keys(["klcd"]).await;
    assert_matches!(app.notice(), Some(Notice::Warning(Warning::NoComments)));
    assert!(bodies(&app).iter().any(|body| body == "On x."));

    app.keys(["hkcd"]).await;
    assert!(!bodies(&app).iter().any(|body| body == "On a."));
    assert!(bodies(&app).iter().any(|body| body == "On x."));

    app.keys(["cd"]).await;
    assert_matches!(app.notice(), Some(Notice::Warning(Warning::NoComments)));
    assert!(bodies(&app).iter().any(|body| body == "On x."));
}

/// A comment on lines whose middle the agent reverted spans two hunks, and `cd` on the first hunk deletes it, although
/// it shows under the second.
#[tokio::test(flavor = "multi_thread")]
async fn cd_on_a_hunk_deletes_a_comment_whose_lines_reach_into_the_next_hunk() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("f", Some(&lines(&[])))]);
    repo.set_trunk(&trunk);
    let changed = (6..=16).map(|line| (line, "changed")).collect_vec();
    let commit = repo.commit(&[&trunk], "change", &[("f", Some(&lines(&changed)))]);
    repo.edit(&commit);
    let mut app = TestApp::launch(repo.root()).await;
    // The removed lines 6 to 16, after the three lines of context.
    app.keys(["ljlljjjvjjjjjjjjjj"]).await;
    app.write_comment("Across.").await;
    app.keys(["<esc>"]).await;

    // The agent changes the lines 7 to 15 back, which leaves a hunk for each of the lines 6 and 16, and the comment
    // shows under the removed line 16, in the second hunk.
    let rewritten = repo.rewrite(&commit, &[("f", Some(&lines(&[(6, "changed"), (16, "changed")])))]);
    repo.edit(&rewritten);
    app.wait_until_state(|app| {
        app.diff_pane().lines().any(|line| {
            matches!(line.item, DiffItem::HunkHeader { ref header, .. } if header == "@@ -13,7 +13,7 @@")
        })
    })
    .await;
    app.settle().await;
    let diff_lines = app.diff_pane().lines().collect_vec();
    let l16 = diff_lines
        .iter()
        .position(|line| {
            matches!(
                &line.item,
                DiffItem::Rows {
                    sides: RowSides::Inline(side),
                    ..
                } if matches!(&side.line, SideLine::Text(text) if text.text == "l16")
            )
        })
        .expect("l16 is shown");
    assert_matches!(
        &diff_lines[l16 + 1].item,
        DiffItem::Comment { comment, .. } if comment.comment.body.as_ref() == "Across."
    );

    // The first hunk.
    app.keys(["Hlzg<esc>jl"]).await;
    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("f")),
            PathStep::Hunk { index: 0, count: 2 },
        ]
    );
    app.keys(["cd"]).await;

    assert_matches!(app.notice(), Some(Notice::Info(Info::Deleted(1))));
    assert_eq!(app.comments().count(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn u_after_a_reload_brings_back_a_deleted_comment_where_its_line_moved() {
    let mut repo = one_file("a.rs", "fn a() {}\n");
    let commit = repo.working_copy();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["ljll"]).await;
    app.write_comment("Name it better.").await;
    app.keys(["scyd"]).await;
    assert_eq!(app.list_panel().header().len, 0);

    // The agent adds a line above the line of the comment, which changes the hunk.
    let rewritten = repo.rewrite(&commit, &[("a.rs", Some("// The a.\nfn a() {}\n"))]);
    repo.edit(&rewritten);
    app.wait_until_state(|app| app.diff_texts().iter().any(|line| line.text == "// The a."))
        .await;
    app.settle().await;
    app.keys(["u"]).await;

    assert_matches!(
        app.notice(),
        Some(Notice::Info(Info::Undid(summary))) if summary == "deleting 1 comment"
    );
    let diff_lines = app.diff_pane().lines().collect_vec();
    let fn_a = diff_lines
        .iter()
        .position(|line| {
            matches!(
                &line.item,
                DiffItem::Rows {
                    sides: RowSides::Inline(side),
                    ..
                } if matches!(&side.line, SideLine::Text(text) if text.text == "fn a() {}")
            )
        })
        .expect("fn a() {} is shown");
    assert_matches!(
        &diff_lines[fn_a + 1].item,
        DiffItem::Comment { comment, .. } if comment.comment.body.as_ref() == "Name it better." && comment.comment.sent
    );
}
