use crossterm::event::KeyCode;
use indoc::indoc;
use jujuba::Event;
use repo_fixture::TestRepo;
use tempfile::TempDir;

use crate::{Harness, Screen};

use super::support::*;

/// Where a comment on text of a range of several commits shows depends on the range's commits, and not on whether the
/// app listed the range's files, which it does only while the selection is on the range. So after a restart, which
/// selects one commit, the comments list still lists the comment.
#[tokio::test(flavor = "multi_thread")]
async fn a_comment_on_text_of_a_range_is_listed_after_a_restart() {
    let repo = stack();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = Harness::launch_in(repo.root(), state_dir.path()).await;
    app.resize(160, 40);
    press(&mut app, "zg\x1bvze\x1b").await;
    app.keys("lll").await;
    write_comment(&mut app, "On a line of two commits.").await;
    press(&mut app, "Hzg\x1b").await;
    write_comment(&mut app, "On one commit.").await;
    app.keys("sc").await;
    assert_eq!(comment_count(&app.screen()), "2", "{}", app.screen());
    app.key(KeyCode::Esc).await;
    let mut app = restart(app, repo.root(), state_dir.path()).await;
    app.resize(160, 40);
    app.keys("sc").await;
    app.settle().await;

    assert_eq!(comment_count(&app.screen()), "2", "{}", app.screen());
}

/// When a worker locates a comment in an older stack, and its answer arrives after the next stack, the app ignores the
/// answer and locates the comment again in the newer stack.
#[tokio::test(flavor = "multi_thread")]
async fn a_comment_located_in_an_older_stack_is_located_again_in_the_newer_one() {
    let repo = two_hunks();
    let mut app = Harness::launch(repo.root()).await;
    // From the commit to the file, its second hunk, and the hunk's fifth row, the added line `eighteen`.
    app.keys("ljljljjjj").await;
    write_comment(&mut app, "Spell it out.").await;
    app.keys("sc").await;
    app.key(KeyCode::Enter).await;
    let screen = app.screen();
    assert!(screen.contains("f:18  open"), "{screen}");

    // The agent adds three lines above, and the test holds back where the worker located the comment.
    let above = indoc! {"
        a
        b
        c
    "};
    repo.write("f", &format!("{above}{}", lines(&[(2, "two"), (18, "eighteen")])));
    let is_location = |event: &Event| matches!(event, Event::Located { .. });
    let held = hold_events(&mut app, is_location, is_location).await;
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

    app.wait_for("f:23  open").await;
}

/// A comment whose text the agent moved shows at the text's new place, and a comment whose text the agent changed
/// shows as outdated. The store keeps both comments as the user wrote them, so a restart finds them in the same places.
#[tokio::test(flavor = "multi_thread")]
async fn comments_show_where_their_text_is_now_and_the_store_keeps_them_as_written() {
    let repo = one_file("f", &ten_lines("f"));
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = Harness::launch_in(repo.root(), state_dir.path()).await;
    app.resize(160, 40);
    app.keys("ljlljj").await;
    write_comment(&mut app, "Moves down.").await;
    app.keys("jjjj").await;
    write_comment(&mut app, "Goes away.").await;
    app.keys("sc").await;
    let screen = app.screen();
    assert!(screen.contains("f:3  open") && screen.contains("f:7  open"), "{screen}");
    app.key(KeyCode::Esc).await;
    app.settle().await;
    let written = saved_comments(state_dir.path()).await;

    // The agent adds two lines above both and changes the line of the second.
    let changed = ten_lines("f").replace("line 7 of f", "line 7, changed");
    repo.write("f", &format!("new\nlines\n{changed}"));
    app.wait_for("line 7, changed").await;
    let shows_both = |screen: &Screen| {
        screen.contains("f:5  open") && screen.contains("f:7  open") && screen.contains("Lines changed · Goes away.")
    };
    app.keys("sc").await;
    app.wait_until(shows_both).await;
    app.key(KeyCode::Esc).await;
    app.close().await;
    assert_eq!(saved_comments(state_dir.path()).await, written);

    let mut app = Harness::launch_in(repo.root(), state_dir.path()).await;
    app.resize(160, 40);
    app.keys("sc").await;
    app.wait_until(shows_both).await;
    app.close().await;
    assert_eq!(saved_comments(state_dir.path()).await, written);
}

/// The agent often changes the line of a token that a comment is on without changing the token, such as when it adds
/// an argument after a name, and the comment stays on the token, also after a restart.
#[tokio::test(flavor = "multi_thread")]
async fn a_comment_on_a_token_follows_it_when_the_agent_edits_its_line() {
    let repo = two_files();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = Harness::launch_in(repo.root(), state_dir.path()).await;
    app.keys("ljllljj").await;
    write_comment(&mut app, "Name it after what it does.").await;

    repo.write("a.rs", "pub fn a(x: u8) {}\n");
    app.wait_for("+pub fn a(x: u8) {}").await;
    app.settle().await;
    let check = |app: &mut Harness| {
        let screen = app.screen();
        assert!(
            row_after(screen.to_string().lines(), "+pub fn a(x: u8) {}")
                .is_some_and(|row| row.contains("┃ Name it after what it does.") && !row.contains("Lines changed")),
            "{screen}"
        );
        assert!(is_commented(app, "+pub fn a(x: u8) {}", "a(x"), "{screen}");
        assert!(!is_commented(app, "+pub fn a(x: u8) {}", "fn a"), "{screen}");
        assert!(!is_commented(app, "+pub fn a(x: u8) {}", "(x"), "{screen}");
    };
    check(&mut app);
    let mut app = restart(app, repo.root(), state_dir.path()).await;
    check(&mut app);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rename_in_the_working_copy_shows_after_a_snapshot_and_takes_the_comments_along() {
    let changed = ten_lines("old").replace("line 5 of old", "line 5, changed");
    let repo = renaming(&[("old", Some(&changed))]);
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = Harness::launch_in(repo.root(), state_dir.path()).await;

    // A comment on the file, from the commit to its first file.
    app.keys("lj").await;
    write_comment(&mut app, "Keep this file?").await;
    app.keys("sc").await;
    app.key(KeyCode::Enter).await;

    // The agent renames the file.
    repo.write("new", &changed);
    std::fs::remove_file(repo.root().join("old")).expect("the file can be removed");
    // The comment moves to the new path once a worker found where the file went.
    app.wait_until(|screen| shows_entry(screen, "old → new") && screen.contains("new  open"))
        .await;

    // The comment stays on the new path after a restart, as the app finds it there again. The commit is selected, so
    // that the diff pane shows the file whatever the selection fell to when the file went away.
    app.keys("H").await;
    let mut app = restart(app, repo.root(), state_dir.path()).await;
    app.resize(200, 30);
    let screen = app.wait_for("Keep this file?").await;
    assert!(screen.contains("new  open"), "{screen}");

    // The agent renames the file again, so the commit renames `old` to `newer`, and the comment follows.
    repo.write("newer", &changed);
    std::fs::remove_file(repo.root().join("new")).expect("the file can be removed");
    let screen = app.wait_until(|screen| shows_entry(screen, "old → newer")).await;
    assert!(
        screen.contains("newer  open"),
        "the comment moved to the newer path:\n{screen}"
    );
    app.keys("H").await;
    let mut app = restart(app, repo.root(), state_dir.path()).await;
    app.resize(200, 30);
    let screen = app.wait_for("Keep this file?").await;
    assert!(screen.contains("newer  open"), "{screen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn comments_follow_a_file_that_the_commit_adds_to_another_path() {
    let repo = one_file("added", &ten_lines("added"));
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = Harness::launch_in(repo.root(), state_dir.path()).await;

    // A comment on the file's first line, from the commit, which the comments list shows in the list panel.
    app.keys("ljll").await;
    write_comment(&mut app, "Why this line?").await;
    app.keys("sc").await;
    app.key(KeyCode::Enter).await;
    assert!(app.screen().contains("added:1  open"), "{}", app.screen());

    // The agent moves the file, and changes another of its lines, so the commit adds it at the new path.
    let changed = ten_lines("added").replace("line 9 of added", "line 9, changed");
    repo.write("moved", &changed);
    std::fs::remove_file(repo.root().join("added")).expect("the file can be removed");
    app.wait_for("moved:1  open").await;

    // The comment stays on the new path after a restart, as the app finds it there again. The commit is selected, so
    // that the diff pane shows the file whatever the selection fell to when the file went away.
    app.keys("H").await;
    let mut app = restart(app, repo.root(), state_dir.path()).await;
    let screen = app.wait_for("Why this line?").await;
    assert!(screen.contains("moved:1  open"), "{screen}");
}

/// The app keeps the texts of the full diffs only for the commits near the focus, so a comment on an old commit must
/// find its lines without them, also when its lines changed while the app was closed.
#[tokio::test(flavor = "multi_thread")]
async fn a_sent_comment_far_from_the_focus_finds_its_changed_lines_after_a_restart() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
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
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = Harness::launch_in(repo.root(), state_dir.path()).await;
    // The hunk of `a.rs` in the oldest commit, which comes first in review order after the commit's description.
    app.keys("suj").await;
    app.key(KeyCode::Enter).await;
    app.keys("cc").await;
    app.type_text("Why 1?\n").await;
    app.key(KeyCode::Esc).await;
    app.keys("sc%y").await;
    app.key(KeyCode::Enter).await;
    // The next start restores the selection on the middle commit, whose neighbours aren't the oldest commit.
    press(&mut app, "hhhzg\x1bjj").await;
    assert!(focused_commit_row(&mut app).contains("commit 3"), "{}", app.screen());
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
    let mut app = Harness::launch_in(repo.root(), state_dir.path()).await;
    app.keys("sc").await;

    assert!(
        app.screen().contains("Sent · lines changed · Why 1?"),
        "{}",
        app.screen()
    );
}

/// A comment on lines of the combined diff anchors to the text that the diff shows, the version of the newest commit
/// that changes the file, and shows there again after a restart, where the comments list selects its lines.
#[tokio::test(flavor = "multi_thread")]
async fn a_comment_on_lines_of_the_combined_diff_anchors_to_the_version_shown_and_survives_a_restart() {
    let repo = added_then_removed();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = Harness::launch_in(repo.root(), state_dir.path()).await;
    app.resize(160, 40);
    // Both commits, then the second hunk of their file `f`, which changes `l18`.
    press(&mut app, "zg\x1bvj").await;
    app.key(KeyCode::Esc).await;
    app.keys("llj").await;
    write_comment(&mut app, "Why Y18?").await;
    assert!(app.screen().contains("┃ Why Y18?"), "{}", app.screen());

    let mut app = restart(app, repo.root(), state_dir.path()).await;
    app.resize(160, 40);
    let screen = app.wait_until(|screen| screen.contains("┃ Why Y18?")).await;
    assert!(app.screen().pane("Files").header.contains("2 commits"), "{screen}");
    assert!(focus_path(&mut app).ends_with("› f › hunk 2/2"), "{screen}");

    // The comments list selects the commented lines in the range again, from another commit.
    app.keys("Hj").await;
    app.keys("sc").await;
    assert!(
        app.screen().pane("Files").header.contains("2 commits"),
        "{}",
        app.screen()
    );
    assert!(focus_path(&mut app).contains("› f › hunk 2/2 ›"), "{}", app.screen());

    // The quoted lines are those of the newer commit, which removed the line `tmp` that the older one added.
    app.keys("%y").await;
    let yanked = app.yanked().join("");
    assert!(
        yanked.contains("(2 commits)") && yanked.contains("Y18") && !yanked.contains("tmp"),
        "{yanked}"
    );
}

/// A comment on a file of the combined diff belongs to the range of commits: it shows in that diff and in the combined
/// diff of a larger range, but not in the diff of one commit of the range, and it stays on the range after a restart,
/// where the comments list selects the range.
#[tokio::test(flavor = "multi_thread")]
async fn a_comment_on_a_file_of_the_combined_diff_belongs_to_the_range() {
    let (repo, [_, middle, newest]) = three_commits();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = Harness::launch_in(repo.root(), state_dir.path()).await;
    app.resize(160, 40);

    // The newest and the middle commit, then the file `m`.
    press(&mut app, "zg\x1bvj").await;
    app.key(KeyCode::Esc).await;
    app.keys("l").await;
    write_comment(&mut app, "Why m?").await;
    assert!(app.screen().contains("┃ Why m?"), "{}", app.screen());

    // All three commits.
    app.keys("h%").await;
    assert!(
        app.screen().pane("Files").header.contains("3 commits"),
        "{}",
        app.screen()
    );
    assert!(app.screen().contains("┃ Why m?"), "{}", app.screen());

    // The middle commit, which changes `m`, alone.
    press(&mut app, "zg\x1bj").await;
    assert!(focus_path(&mut app).starts_with(&middle), "{}", app.screen());
    assert!(!app.screen().contains("┃ Why m?"), "{}", app.screen());

    // The comments list selects the comment's range.
    let mut app = restart(app, repo.root(), state_dir.path()).await;
    app.resize(160, 40);
    app.keys("sc").await;
    assert!(
        app.screen().pane("Files").header.contains("2 commits"),
        "{}",
        app.screen()
    );
    assert!(app.screen().contains("┃ Why m?"), "{}", app.screen());
    let rows = app.screen().pane("Comments").rows;
    assert!(
        rows.iter()
            .any(|row| row.starts_with(&format!("{middle}..{newest}")) && row.contains("Why m?")),
        "{rows:?}\n{}",
        app.screen()
    );
}

/// When the agent abandons an end of a comment's range, the end steps inward to the nearest commit of the range that is
/// left, as an end of the selection does, and the comment stays on the commits that are left.
#[tokio::test(flavor = "multi_thread")]
async fn an_abandoned_end_of_a_comment_s_range_steps_inward() {
    let (mut repo, [oldest, middle, _]) = three_commits();
    repo.edit(&repo.find("middle"));
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 40);

    // A comment on all three commits.
    press(&mut app, "zg\x1bvjj").await;
    app.key(KeyCode::Esc).await;
    write_comment(&mut app, "Why?").await;

    repo.abandon(&repo.find("newest"));
    app.wait_until(|screen| screen.line_with(" newest").is_none()).await;
    app.keys("sc").await;

    // The panel cuts the comment's text, and it lists only this comment.
    let rows = app.screen().pane("Comments").rows;
    assert!(
        rows.iter().any(|row| row.starts_with(&format!("{oldest}..{middle}"))),
        "{rows:?}\n{}",
        app.screen()
    );
}
