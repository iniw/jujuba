use crossterm::event::KeyCode;
use itertools::Itertools as _;
use jujuba::{Options, ReviewRange};
use repo_fixture::TestRepo;
use rstest::rstest;
use tempfile::TempDir;

use crate::Harness;

use super::support::*;

#[tokio::test(flavor = "multi_thread")]
async fn r_marks_a_hunk_and_moves_to_the_next_unreviewed_one() {
    let repo = two_files();
    let mut app = Harness::launch(repo.root()).await;

    // From the commit, `l` enters its description, `j` goes to the first file, and `l` enters its hunk.
    app.keys("ljl").await;
    app.keys("r").await;
    let screen = app.screen();

    assert!(
        screen.contains("› b.rs › hunk 1/1"),
        "the selection moves to the next hunk:\n{screen}"
    );
    // The files pane counts the file's reviewed hunks.
    assert!(
        screen.line_with(" a.rs").is_some_and(|line| line.contains("1/1")),
        "{screen}"
    );
    assert!(
        !screen.contains("✓"),
        "only a reviewed hunk's header has a check mark:\n{screen}"
    );
    assert!(screen.pane("Stack").header.contains(" 1/3"), "{screen}");

    // `hkl` goes back to the reviewed hunk, and `r` unmarks it and stays on it.
    app.keys("hklr").await;
    let screen = app.screen();

    assert!(screen.contains("› a.rs › hunk 1/1"), "{screen}");
    assert!(screen.pane("Stack").header.contains(" 0/3 "), "{screen}");
}

/// `r` in the stack pane marks the selected commit and moves to the next one left to review, from the oldest to the
/// newest and then around to the oldest, and stays on a commit that it unmarks.
#[tokio::test(flavor = "multi_thread")]
async fn r_marks_a_commit_and_moves_to_the_next_unreviewed_one() {
    let (repo, [oldest, middle, newest]) = three_commits();
    let mut app = Harness::launch(repo.root()).await;

    press(&mut app, "ze\x1bk").await;
    assert_eq!(focus_path(&mut app), middle);
    app.keys("r").await;
    assert_eq!(focus_path(&mut app), newest);

    // From the oldest commit, `r` skips the reviewed middle one.
    press(&mut app, "ze\x1b").await;
    app.keys("r").await;
    assert_eq!(focus_path(&mut app), newest);

    app.keys("r").await;
    let status = statusline(&mut app);
    assert!(status.contains("Nothing left to review"), "{status}");
    assert_eq!(focus_path(&mut app), newest, "r stays on the last one");

    // `r` on a reviewed commit unmarks it and stays on it, which takes away the notice that nothing is left. Each
    // commit has a description and a file to review.
    app.keys("r").await;
    let screen = app.screen();
    assert!(
        !statusline(&mut app).contains("Nothing left to review") && screen.pane("Stack").header.contains(" 4/6"),
        "{screen}"
    );
    assert_eq!(focus_path(&mut app), newest);
    press(&mut app, "ze\x1b").await;
    app.keys("r").await;
    assert_eq!(focus_path(&mut app), oldest);
    assert!(app.screen().pane("Stack").header.contains(" 2/6"), "{}", app.screen());

    // From the newest commit, `r` wraps around to the oldest one that is left to review.
    press(&mut app, "zg\x1b").await;
    app.keys("r").await;
    assert_eq!(focus_path(&mut app), oldest);
}

/// `r` on the last files of a commit selects its description, which comes before them, rather than the next commit.
#[tokio::test(flavor = "multi_thread")]
async fn r_on_the_files_of_a_commit_selects_its_description_before_the_next_commit() {
    let repo = stack();
    let mut app = Harness::launch(repo.root()).await;

    // The file of the older commit, which the newer one follows in review order.
    app.keys("jlj").await;
    app.keys("r").await;

    let path = focus_path(&mut app);
    assert!(path.ends_with(" › description"), "{path}");
    assert!(
        app.screen()
            .pane("Diff")
            .rows
            .iter()
            .any(|row| row.contains("first: add b")),
        "{}",
        app.screen()
    );
}

/// A commit without a description has a hunk with one line that says so, but nothing to review there: the
/// description's progress is `0/0`, complete, `r` on the commit doesn't mark it, `r` inside it moves to the next
/// unreviewed node without marking anything, and the commit's progress counts its files.
#[tokio::test(flavor = "multi_thread")]
async fn an_empty_description_has_a_hunk_with_one_line_that_counts_for_nothing() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(&[&trunk], "", &[("a.rs", Some("fn a() {}\n"))]);
    repo.edit(&commit);
    let mut app = Harness::launch(repo.root()).await;

    // `r` on the commit marks its file and not its description.
    app.keys("ru").await;
    assert!(
        statusline(&mut app).contains("Undid marking 1 hunk reviewed"),
        "{}",
        app.screen()
    );

    app.keys("lll").await;
    assert!(
        focus_path(&mut app).ends_with("› description › hunk 1/1 › line 1"),
        "{}",
        app.screen()
    );

    // `r` on the empty description's hunk moves to the next unreviewed hunk without marking anything.
    app.keys("hr").await;
    let screen = app.screen();
    assert!(focus_path(&mut app).ends_with("› a.rs › hunk 1/1"), "{screen}");
    assert!(screen.pane("Stack").header.contains(" 0/1 "), "{screen}");
    let unreviewed = screen.pane("Unreviewed").rows;
    assert!(unreviewed.len() == 1 && unreviewed[0].contains("a.rs"), "{screen}");

    // On the description's line and on its row in the files pane, `r` moves to the next unreviewed node at that level.
    app.keys("hkllr").await;
    assert!(
        focus_path(&mut app).ends_with("› a.rs › hunk 1/1 › 1"),
        "{}",
        app.screen()
    );
    app.keys("hhkr").await;
    assert!(focus_path(&mut app).ends_with("› a.rs"), "{}", app.screen());
    assert!(app.screen().pane("Stack").header.contains(" 0/1 "), "{}", app.screen());

    // When nothing else is left to review, `r` on the empty description says so without marking anything.
    app.keys("rkr").await;
    assert!(
        statusline(&mut app).contains("Nothing left to review"),
        "{}",
        app.screen()
    );
    assert!(focus_path(&mut app).ends_with("› description"), "{}", app.screen());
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
    let change = &empty.change_id().to_string()[..4];
    let mut app = Harness::launch(repo.root()).await;

    let screen = app.screen();
    assert!(
        screen
            .line_with(&format!("@ {change}"))
            .is_some_and(|row| row.contains("0/0")),
        "{screen}"
    );
    let unreviewed = screen.pane("Unreviewed").rows;
    assert!(
        !unreviewed.is_empty() && unreviewed.iter().all(|row| !row.starts_with(change)),
        "{screen}"
    );
    assert!(screen.pane("Stack").header.contains(" 0/2 "), "{screen}");

    // `r` on the described commit reviews the whole stack.
    app.keys("jr").await;
    let screen = app.screen();
    assert!(screen.pane("Stack").header.contains(" 2/2 "), "{screen}");

    let described = repo.describe(&empty, "wip");
    repo.edit(&described);
    app.wait_until(|screen| screen.pane("Stack").header.contains(" 2/3 "))
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn r_finishes_a_commit_before_moving_to_the_next_commit() {
    let repo = stack();
    let mut app = Harness::launch(repo.root()).await;
    // The older commit, its folder `src/`, and the hunk of its file.
    app.keys("jljl").await;
    assert!(
        focus_path(&mut app).ends_with("› src/lib.rs › hunk 1/1"),
        "{}",
        app.screen()
    );

    app.keys("r").await;
    let path = focus_path(&mut app);
    assert!(path.ends_with("› description › hunk 1/1"), "{path}");
    let diff = app.screen().pane("Diff");
    assert!(diff.rows.iter().any(|row| row.contains("first: add b")), "{diff:?}");

    app.keys("r").await;
    let path = focus_path(&mut app);
    assert!(path.ends_with("› description › hunk 1/1"), "{path}");
    assert!(
        app.screen()
            .pane("Diff")
            .rows
            .iter()
            .any(|row| row.contains("second: add c")),
        "{}",
        app.screen()
    );

    app.keys("r").await;
    let path = focus_path(&mut app);
    assert!(path.ends_with("› src/c.rs › hunk 1/1"), "{path}");
}

/// After `r`, the files pane selects the next file that is left to review after the selection, and only then wraps
/// around to the files before it.
#[tokio::test(flavor = "multi_thread")]
async fn r_in_the_files_pane_goes_forward_before_it_wraps_around() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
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
    let mut app = Harness::launch(repo.root()).await;

    // The description, then the files 1 and 2, then file 4, which skips file 3.
    app.keys("lrrrjr").await;
    assert!(focus_path(&mut app).ends_with(" › f5.rs"), "{}", app.screen());
    app.keys("r").await;
    assert!(focus_path(&mut app).ends_with(" › f6.rs"), "{}", app.screen());
    app.keys("r").await;
    assert!(focus_path(&mut app).ends_with(" › f3.rs"), "{}", app.screen());
}

#[tokio::test(flavor = "multi_thread")]
async fn undos_and_as_many_redos_leave_the_review_as_it_was() {
    let repo = two_files();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = Harness::launch_in(repo.root(), state_dir.path()).await;
    // Sends a comment on the line of `a.rs`, then marks its hunk, which deletes the comment, and the hunk of `b.rs`.
    app.keys("ljll").await;
    write_comment(&mut app, "Sent.").await;
    app.keys("scy").await;
    app.key(KeyCode::Enter).await;
    app.keys("hrr").await;
    // The counts of the files and of the commit, and whether the comment is deleted.
    let reviewed = |app: &mut Harness| {
        let screen = app.screen();
        let rows = ["Stack", "Files"]
            .into_iter()
            .flat_map(|name| screen.pane(name).rows)
            .collect_vec();
        // The count on the row of the stack or files pane that shows `text`.
        let count = |text: &str| {
            let row = rows.iter().find(|row| row.contains(text)).map_or("", String::as_str);
            row.split('┊')
                .flat_map(str::split_whitespace)
                .find(|word| word.contains('/') && word.chars().all(|char| char.is_ascii_digit() || char == '/'))
                .unwrap_or_default()
                .to_owned()
        };
        (
            count(" a.rs"),
            count(" b.rs"),
            count("@ lwrp"),
            screen.pane("Comments").header == "Comments · 0/0",
        )
    };
    let before = reviewed(&mut app);
    assert_eq!(
        before,
        ("1/1".to_owned(), "1/1".to_owned(), "2/3".to_owned(), true),
        "{}",
        app.screen()
    );

    app.keys("uuu").await;
    assert_eq!(
        app.screen().pane("Comments").header,
        "Comments · 1/1",
        "{}",
        app.screen()
    );
    app.keys("jkhl").await;
    app.keys("UUU").await;

    assert_eq!(reviewed(&mut app), before, "{}", app.screen());
    app.keys("U").await;
    assert!(statusline(&mut app).contains("Nothing to redo"), "{}", app.screen());
    let mut app = restart(app, repo.root(), state_dir.path()).await;
    assert_eq!(
        reviewed(&mut app),
        before,
        "the store has the same review:\n{}",
        app.screen()
    );
}

/// `r` on the last item that the pane or the list has left to review in the newest commit leaves the selection where it
/// is, in the pane or the list that has the focus. The pane cases mark the description first, which `r` would
/// otherwise wrap around to. In the unreviewed list, `rrr` marks the descriptions and all but the last hunk.
#[rstest]
#[case::at_the_hunk_level("lrl")]
#[case::at_the_entry_level("lr")]
#[case::in_the_unreviewed_list("surrr")]
#[tokio::test(flavor = "multi_thread")]
async fn r_at_the_end_of_the_newest_commit_stays_there(#[case] keys: &str) {
    let repo = stack();
    let mut app = Harness::launch(repo.root()).await;
    app.keys(keys).await;
    let (before, focused) = (focus_path(&mut app), focused_title(&mut app));

    app.keys("r").await;

    let status = statusline(&mut app);
    assert!(status.contains("Nothing left to review"), "{status}");
    assert_eq!(focus_path(&mut app), before);
    assert_eq!(focused_title(&mut app), focused, "{}", app.screen());
}

/// The evolution list lists the versions of one commit, and `r` marks the selection, so neither does anything on a
/// range without commits, and each says why.
#[rstest]
#[case::evolution_list("se", "The stack has no commits")]
#[case::mark("r", "`r` has no commits to mark")]
#[tokio::test(flavor = "multi_thread")]
async fn a_key_on_a_range_without_commits_says_that_the_stack_has_none(#[case] keys: &str, #[case] message: &str) {
    let repo = stack();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = Harness::launch_with(Options {
        review_range: ReviewRange::Range {
            base: Some("trunk()".into()),
            head: Some("trunk()".into()),
        },
        ..Harness::options(repo.root(), state_dir.path())
    })
    .await;

    app.keys(keys).await;

    let status = statusline(&mut app);
    assert!(status.contains(message), "{}", app.screen());
}
