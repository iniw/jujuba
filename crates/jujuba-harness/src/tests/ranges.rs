use crossterm::event::KeyCode;
use rstest::rstest;

use crate::Harness;

use super::support::*;

/// A selection of several commits shows as one revision. The files pane lists only the files that the commits change
/// together, since each description belongs to its own commit. `l` goes into these entries, and `h` back to the
/// commits.
#[tokio::test(flavor = "multi_thread")]
async fn a_selection_of_several_commits_lists_the_files_that_they_change_together() {
    let repo = stack();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 30);

    press(&mut app, "zg\x1bvj").await;

    let screen = app.screen();
    assert!(app.screen().pane("Files").header.contains("2 commits"), "{screen}");
    assert_eq!(
        files_rows(&mut app),
        ["0/2 ▾ src/", "0/1 c.rs", "0/1 lib.rs"],
        "{screen}"
    );
    // The files of the selection are those that the commits change together, from the trunk to the newest commit.
    assert!(
        screen.contains("+fn c() {}") && screen.contains("+fn b() {}"),
        "{screen}"
    );

    app.keys("l").await;
    assert!(focus_path(&mut app).ends_with("› src/c.rs"), "{}", app.screen());
    app.keys("h").await;
    let screen = app.screen();
    assert_eq!(focused_title(&mut app).as_deref(), Some("Stack"), "{screen}");
    assert!(screen.line_with(" Diff · ").is_some(), "{screen}");
}

/// `%` in the stack pane, `%` in the files pane and `l` show the whole stack in the diff pane: the hunks of every file,
/// without the descriptions, which belong to their own commits, and `j` goes through them from one file to the next.
/// The keys wait for the files of the range when they come before the files load.
#[tokio::test(flavor = "multi_thread")]
async fn percent_in_the_stack_and_the_files_pane_then_l_reads_the_whole_stack() {
    let (repo, _) = three_commits();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 40);

    app.keys("%l%l").await;
    let screen = app.screen();
    assert!(app.screen().pane("Files").header.contains("3 commits"), "{screen}");
    assert!(
        ["m", "n", "o"].iter().all(|file| shows_entry(&screen, file)),
        "{screen}"
    );
    let diff = screen.pane("Diff");
    assert!(
        diff.header.contains("3 files") && !diff.header.contains("description"),
        "{screen}"
    );
    assert!(!diff.rows.iter().any(|row| row.contains("description")), "{screen}");

    // The hunks of `m`, `n` and `o`.
    assert!(focus_path(&mut app).ends_with("› m › hunk 1/1"), "{screen}");
    app.keys("jj").await;
    assert!(focus_path(&mut app).ends_with("› o › hunk 1/1"), "{}", app.screen());
}

/// `r` on every file of a range of several commits marks the files in each commit and leaves the descriptions, which
/// the range doesn't show, to the commits, where `r` in the stack pane marks them with the rest of each commit.
#[tokio::test(flavor = "multi_thread")]
async fn r_on_the_files_of_a_range_leaves_the_descriptions_to_their_commits() {
    let (repo, _) = three_commits();
    let mut app = Harness::launch(repo.root()).await;

    app.keys("%l%r").await;
    assert!(app.screen().pane("Stack").header.contains("3/6"), "{}", app.screen());

    app.keys("h").await;
    app.key(KeyCode::Esc).await;
    press(&mut app, "zg\x1br").await;
    assert!(app.screen().pane("Stack").header.contains("4/6"), "{}", app.screen());
}

/// `r` on a file of the combined diff marks it in every selected commit that changes it.
#[tokio::test(flavor = "multi_thread")]
async fn r_on_a_file_of_the_combined_diff_marks_it_in_every_commit() {
    let repo = added_then_removed();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 40);
    assert!(app.screen().pane("Stack").header.contains("0/5"), "{}", app.screen());

    press(&mut app, "zg\x1bvj").await;
    app.key(KeyCode::Esc).await;
    app.keys("lr").await;

    // The two hunks of the older commit and the one of the newer commit.
    assert!(app.screen().pane("Stack").header.contains("3/5"), "{}", app.screen());
    let rows = app.screen().pane("Stack").rows;
    assert!(
        rows.iter().any(|row| row.contains("first") && row.contains("2/3"))
            && rows.iter().any(|row| row.contains("second") && row.contains("1/2")),
        "{}",
        app.screen()
    );
}

/// A selection of commits is the commits between two ends, named by their changes, so it follows what the agent does to
/// the stack: a commit that the agent inserts between the ends joins the range, an end that the agent abandons steps
/// inward to the nearest commit that is left, and a single commit that the agent abandons is replaced by its child.
#[rstest]
#[case::an_inserted_commit_joins_the_range("zg\x1bvj", "insert", "3 commits")]
#[case::an_abandoned_end_steps_inward("zg\x1bvj", "abandon the middle", "newest")]
#[case::a_single_abandoned_commit_gives_way_to_its_child("zg\x1bj", "abandon the middle", "newest")]
#[tokio::test(flavor = "multi_thread")]
async fn a_selection_of_commits_follows_the_agent_s_rewrites(
    #[case] keys: &str,
    #[case] rewrite: &str,
    #[case] expected: &str,
) {
    let (mut repo, _) = three_commits();
    let (middle, newest) = (repo.find("middle"), repo.find("newest"));
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 30);
    press(&mut app, keys).await;

    match rewrite {
        "insert" => {
            let inserted = repo.commit(&[&middle], "inserted", &[("i", Some("i\n"))]);
            let newest = repo.rebase(&newest, &inserted);
            repo.edit(&newest);
        }
        _ => repo.abandon(&middle),
    }

    wait_for_selected_commits(&mut app, expected).await;
}

/// Waits until the files pane's header or a selected row of the stack pane shows `expected`.
async fn wait_for_selected_commits(app: &mut Harness, expected: &str) {
    app.wait_until(|screen| {
        screen.line_with("┌ Files").is_some_and(|line| line.contains(expected))
            || screen.selected_lines().any(|line| line.contains(expected))
    })
    .await;
}

/// In the combined diff of several commits, a hunk holds the commits that changed its lines, and not a commit that
/// changed only other lines of its file: the older commit changed `l2` and the newer one `l18`. `titles` are those of
/// the commit that holds the hunk and of the other commit.
#[rstest]
#[case::older_commit_s_line("ll", "hunk 1/2", ["first", "second"])]
#[case::newer_commit_s_line("llj", "hunk 2/2", ["second", "first"])]
#[tokio::test(flavor = "multi_thread")]
async fn a_hunk_of_the_combined_diff_holds_the_commits_that_changed_its_lines(
    #[case] keys: &str,
    #[case] hunk: &str,
    #[case] titles: [&str; 2],
) {
    let repo = added_then_removed();
    let mut app = Harness::launch(repo.root()).await;
    press(&mut app, "zg\x1bvj").await;
    app.key(KeyCode::Esc).await;

    app.keys(keys).await;

    assert!(
        focus_path(&mut app).ends_with(&format!("› f › {hunk}")),
        "{}",
        app.screen()
    );
    assert_eq!(
        titles.map(|title| row_background(&mut app, "Stack", title)),
        [jujuba::POSITION_BACKGROUND, jujuba::SELECTION_BACKGROUND],
        "{}",
        app.screen()
    );
}
