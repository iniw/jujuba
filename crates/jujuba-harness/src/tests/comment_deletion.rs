use crossterm::event::KeyCode;
use itertools::Itertools as _;
use repo_fixture::TestRepo;
use rstest::rstest;
use tempfile::TempDir;

use crate::Harness;

use super::support::*;

/// `r` deletes the sent comments under what it marks, also on a line of the hunk that it marks from another node of the
/// hunk, and leaves the open ones. `u` brings back the marks and the comments in one step, and `U` takes them again.
#[rstest]
#[case::line_in_the_tree("", "Diff", "1 hunk", " 1/3 ", "Reviewed")]
#[case::hunk_in_the_tree("h", "Diff", "1 hunk", " 1/3 ", "Reviewed")]
#[case::file_in_the_tree("hh", "Files", "1 hunk", " 1/3 ", "Reviewed")]
#[case::commit_in_the_tree("hhh", "Stack", "1 description and 2 hunks", " 3/3 ", "Nothing left to review")]
#[case::unreviewed_list("suj", "Unreviewed", "1 hunk", " 1/3 ", "Reviewed")]
#[tokio::test(flavor = "multi_thread")]
async fn r_deletes_the_sent_comments_under_what_it_marks(
    #[case] select: &str,
    #[case] focus: &str,
    #[case] marked: &str,
    #[case] progress: &str,
    #[case] reviewed: &str,
) {
    let repo = two_files();
    let mut app = open_and_sent_comments(&repo).await;
    let summary = format!("marking {marked} reviewed and deleting 1 sent comment");

    app.keys(select).await;
    app.keys("r").await;
    let screen = app.screen();
    assert!(screen.pane("Stack").header.contains(progress), "{screen}");
    assert!(
        statusline(&mut app).contains(&format!("{reviewed} · deleted 1 sent comment")),
        "{screen}"
    );
    assert_eq!(focused_title(&mut app).as_deref(), Some(focus), "{screen}");
    assert_eq!(listed_comments(&mut app).await, ["On the file."]);

    app.keys("u").await;
    let screen = app.screen();
    assert!(statusline(&mut app).contains(&format!("Undid {summary}")), "{screen}");
    assert!(screen.pane("Stack").header.contains(" 0/3 "), "{screen}");
    assert_eq!(listed_comments(&mut app).await, ["On the file.", "On the line."]);

    app.keys("U").await;
    let screen = app.screen();
    assert!(statusline(&mut app).contains(&format!("Redid {summary}")), "{screen}");
    assert!(screen.pane("Stack").header.contains(progress), "{screen}");
    assert_eq!(listed_comments(&mut app).await, ["On the file."]);
}

/// On a hunk that a fold keeps reviewed, `r` unmarks the hunk and keeps the sent comment on its line, and `r` again
/// marks the hunk and deletes the comment. `u` brings the comment back.
#[tokio::test(flavor = "multi_thread")]
async fn r_on_a_hunk_that_a_fold_keeps_reviewed_deletes_the_sent_comments_when_it_marks() {
    let mut repo = series();
    let mut app = Harness::launch(repo.root()).await;
    review_the_series(&mut app).await;
    repo.squash(&[&repo.find("second"), &repo.find("third")], &repo.find("first"));
    app.wait_until(|screen| !screen.contains("third")).await;
    // From the first commit to the first line of the first hunk of `lib.rs`, past its description and `a.rs`.
    app.keys("jljjll").await;
    write_comment(&mut app, "On the fold.").await;
    app.keys("scy").await;
    app.key(KeyCode::Esc).await;

    app.keys("hr").await;
    let screen = app.screen();
    assert!(screen.pane("Stack").header.contains(" 4/5 "), "{screen}");
    assert!(screen.contains("┃ Sent · On the fold."), "{screen}");

    app.keys("r").await;
    let screen = app.screen();
    assert!(screen.pane("Stack").header.contains(" 5/5 "), "{screen}");
    assert!(
        statusline(&mut app).contains("Nothing left to review · deleted 1 sent comment"),
        "{screen}"
    );
    assert!(!screen.contains("On the fold."), "{screen}");

    app.keys("u").await;
    let screen = app.screen();
    assert!(screen.pane("Stack").header.contains(" 4/5 "), "{screen}");
    assert!(screen.contains("┃ Sent · On the fold."), "{screen}");
}

/// The first lines of the comments that the comments list lists, which `sc` opens and `esc` closes.
async fn listed_comments(app: &mut Harness) -> Vec<String> {
    app.keys("sc").await;
    let screen = app.screen();
    app.key(KeyCode::Esc).await;

    ["On the file.", "On the line."]
        .into_iter()
        .filter(|body| screen.pane("Comments").rows.iter().any(|row| row.contains(body)))
        .map(str::to_owned)
        .collect()
}

/// In the files pane of a range of several commits, `r` deletes the sent comments on the range that show under the
/// files that it marks.
#[tokio::test(flavor = "multi_thread")]
async fn r_in_a_range_deletes_the_sent_comments_on_the_range_under_what_it_marks() {
    let repo = stack();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(200, 40);
    press(&mut app, "zg\x1bvze\x1bl").await;
    write_comment(&mut app, "On the file.").await;
    app.keys("scy").await;
    app.key(KeyCode::Esc).await;

    app.keys("r").await;

    assert!(
        statusline(&mut app).contains("· deleted 1 sent comment"),
        "{}",
        app.screen()
    );
    assert!(!app.screen().contains("On the file."), "{}", app.screen());
}

/// `r` deletes no comment when it unmarks.
#[tokio::test(flavor = "multi_thread")]
async fn r_keeps_the_sent_comments_under_what_it_unmarks() {
    let repo = two_files();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(200, 40);
    // Marks `a.rs`, then comments on its line and sends the comment.
    app.keys("ljrk").await;
    app.keys("ll").await;
    write_comment(&mut app, "On the line.").await;
    app.keys("scy").await;
    app.key(KeyCode::Esc).await;
    assert!(app.screen().pane("Stack").header.contains(" 1/3 "), "{}", app.screen());

    app.keys("r").await;

    let screen = app.screen();
    assert!(screen.pane("Stack").header.contains(" 0/3 "), "{screen}");
    assert!(screen.contains("┃ Sent · On the line."), "{screen}");
}

/// Opens `two_files` with an open comment on the file `a.rs` and a sent one on its line, and the selection on the line.
async fn open_and_sent_comments(repo: &TestRepo) -> Harness {
    let mut app = Harness::launch(repo.root()).await;
    // The list panel is wide enough for the comments' first lines.
    app.resize(200, 40);
    // The comments list has the comment on the whole file first, and yanks the one on the line.
    app.keys("lj").await;
    write_comment(&mut app, "On the file.").await;
    app.keys("ll").await;
    write_comment(&mut app, "On the line.").await;
    app.keys("scjy").await;
    app.key(KeyCode::Esc).await;
    assert!(app.screen().contains("┃ Sent · On the line."), "{}", app.screen());

    app
}

#[tokio::test(flavor = "multi_thread")]
async fn u_after_d_brings_the_comment_back_into_the_list_and_the_store() {
    let repo = two_files();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = Harness::launch_in(repo.root(), state_dir.path()).await;
    app.keys("ljll").await;
    write_comment(&mut app, "Keep me.").await;
    app.keys("scyd").await;
    assert_eq!(app.screen().pane("Comments").header, "Comments · 0/0", "{}", app.screen());

    // From the tree, `u` goes back to the comments list, on the comment.
    app.key(KeyCode::Esc).await;
    app.keys("u").await;
    let screen = app.screen();
    assert!(screen.contains("┃ Sent · Keep me."), "{screen}");
    assert_eq!(focused_title(&mut app).as_deref(), Some("Comments"), "{screen}");
    assert!(statusline(&mut app).contains("Undid deleting 1 comment"), "{screen}");
    let mut app = restart(app, repo.root(), state_dir.path()).await;
    let screen = app.screen();
    assert_eq!(screen.pane("Comments").header, "Comments · 1/1", "{screen}");
    assert!(screen.contains("Sent · Keep me."), "it comes back as it was:\n{screen}");
}

/// Whether the bar of the comment whose text starts with `body` is the highlighted one of the comment that the next
/// `cd` deletes.
fn is_next_deleted(app: &mut Harness, body: &str) -> bool {
    app.style_of(&format!("┃ {body}"))
        .is_some_and(|style| style.fg == Some(jujuba::NEXT_DELETED_COMMENT_COLOR))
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
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 40);
    app.keys("ljl").await;
    write_comment(&mut app, "On the hunk.").await;
    // The line 3, or with `keys`, its first token.
    app.keys("ljj").await;
    app.keys(keys).await;
    write_comment(&mut app, body).await;
    // The hunk, or the line.
    app.keys("h").await;

    let [first, second] = order;
    assert!(
        is_next_deleted(&mut app, first) && !is_next_deleted(&mut app, second),
        "{}",
        app.screen()
    );
    app.keys("cd").await;
    let screen = app.screen();
    assert!(!screen.contains(first) && screen.contains(second), "{screen}");

    assert!(is_next_deleted(&mut app, second), "{}", app.screen());
    app.keys("cd").await;
    assert!(!app.screen().contains(second), "{}", app.screen());
}

/// The rows of the files pane are one level, so `cd` there deletes only a comment on the selected row: nothing on a
/// file whose line has a comment, although its folder has one, and on the folder, the folder's comment and not the
/// comment on a file under it. The diff pane shows the levels below, so `cd` on a hunk there leaves the comment on its
/// file.
#[tokio::test(flavor = "multi_thread")]
async fn cd_in_the_files_pane_deletes_only_the_comment_on_the_selected_row() {
    let repo = folders();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 40);
    // The folder `a/`, the file `x.rs` in it, and the line of the file `y.rs` after it.
    app.keys("ljjj").await;
    write_comment(&mut app, "On a.").await;
    app.keys("j").await;
    write_comment(&mut app, "On x.").await;
    app.keys("jll").await;
    write_comment(&mut app, "On y's line.").await;

    // The file `y.rs`.
    app.keys("hhcd").await;
    assert!(
        statusline(&mut app).contains("The selection has no comments"),
        "{}",
        app.screen()
    );
    let screen = app.screen();
    assert!(
        screen.contains("On a.") && screen.contains("On x.") && screen.contains("On y's line."),
        "{screen}"
    );

    // The hunk of `x.rs`.
    app.keys("klcd").await;
    assert!(
        statusline(&mut app).contains("The selection has no comments"),
        "{}",
        app.screen()
    );
    assert!(app.screen().contains("On x."), "{}", app.screen());

    app.keys("hkcd").await;
    let screen = app.screen();
    assert!(!screen.contains("On a.") && screen.contains("On x."), "{screen}");

    app.keys("cd").await;
    assert!(
        statusline(&mut app).contains("The selection has no comments"),
        "{}",
        app.screen()
    );
    assert!(app.screen().contains("On x."), "{}", app.screen());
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
    let mut app = Harness::launch(repo.root()).await;
    // The removed lines 6 to 16, after the three lines of context.
    app.keys("ljlljjjvjjjjjjjjjj").await;
    write_comment(&mut app, "Across.").await;
    app.key(KeyCode::Esc).await;

    // The agent changes the lines 7 to 15 back, which leaves a hunk for each of the lines 6 and 16, and the comment
    // shows under the removed line 16, in the second hunk.
    let rewritten = repo.rewrite(&commit, &[("f", Some(&lines(&[(6, "changed"), (16, "changed")])))]);
    repo.edit(&rewritten);
    app.wait_for("@@ -13,7 +13,7 @@").await;
    app.settle().await;
    assert!(
        row_after(app.screen().to_string().lines(), "-l16").is_some_and(|row| row.contains("┃ Across.")),
        "{}",
        app.screen()
    );

    // The first hunk.
    press(&mut app, "Hlzg\x1bjl").await;
    assert!(statusline(&mut app).contains("› hunk 1/2"), "{}", app.screen());
    app.keys("cd").await;

    assert!(statusline(&mut app).contains("Deleted 1 comment"), "{}", app.screen());
    assert!(!app.screen().contains("Across."), "{}", app.screen());
}

#[tokio::test(flavor = "multi_thread")]
async fn u_after_a_reload_brings_back_a_deleted_comment_where_its_line_moved() {
    let mut repo = one_file("a.rs", "fn a() {}\n");
    let commit = repo.working_copy();
    let mut app = Harness::launch(repo.root()).await;
    app.keys("ljll").await;
    write_comment(&mut app, "Name it better.").await;
    app.keys("scyd").await;
    assert_eq!(app.screen().pane("Comments").header, "Comments · 0/0", "{}", app.screen());

    // The agent adds a line above the line of the comment, which changes the hunk.
    let rewritten = repo.rewrite(&commit, &[("a.rs", Some("// The a.\nfn a() {}\n"))]);
    repo.edit(&rewritten);
    app.wait_for("+// The a.").await;
    app.settle().await;
    app.keys("u").await;
    let screen = app.screen();

    assert!(statusline(&mut app).contains("Undid deleting 1 comment"), "{screen}");
    assert!(
        row_after(screen.to_string().lines(), "+fn a() {}").is_some_and(|row| row.contains("┃ Sent · Name it better.")),
        "{screen}"
    );
}
