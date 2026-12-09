use std::path::Path;

use crossterm::event::KeyCode;
use indoc::indoc;
use itertools::Itertools as _;
use crate::{Event, Options, ReviewRange};
use repo_fixture::TestRepo;
use rstest::rstest;
use tempfile::TempDir;

use super::{TestApp, TIMEOUT};

use super::support::*;

#[tokio::test(flavor = "multi_thread")]
async fn se_lists_the_evolution_of_a_commit_and_enter_goes_to_the_entry() {
    let repo = rewritten_commit();
    let rewritten = repo.working_copy();
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_with(Options {
        review_range: ReviewRange::Range {
            base: Some("trunk()".into()),
            head: Some(rewritten.commit_id().into()),
        },
        ..TestApp::options(repo.root(), state_dir.path())
    })
    .await;

    // The newest evolution entry, numbered from the oldest, is the rewrite, which only added `b`.
    app.resize(160, 30);
    app.keys(["se"]).await;
    let screen = app.screen();
    assert!(
        evolution_place(&mut app) == "Version 2 of 2" && screen.contains("rewrite"),
        "{screen}"
    );
    assert!(
        screen
            .pane("Evolution")
            .rows
            .iter()
            .all(|row| !row.contains('+') && !row.contains('−')),
        "evolution rows stop at the operation description:\n{screen}"
    );
    assert!(shows_entry(&screen, "b") && !shows_entry(&screen, "a"), "{screen}");

    // The older evolution entry created the change, which changed `a`, and the list goes around its ends.
    app.keys(["j"]).await;
    let screen = app.screen();
    assert!(evolution_place(&mut app) == "Version 1 of 2", "{screen}");
    assert!(shows_entry(&screen, "a"), "{screen}");

    app.keys(["jk"]).await;
    assert!(evolution_place(&mut app) == "Version 1 of 2", "{}", app.screen());

    // The items of the evolution list are versions, which `r` doesn't mark.
    app.keys(["r"]).await;
    let screen = app.screen();
    assert!(
        screen.contains("`r` works only in the panes, the Unreviewed list and the Search list"),
        "{screen}"
    );

    // `enter` goes to the entry, whose files `l` and `j` go through, and `esc` closes it.
    app.key(KeyCode::Enter).await;
    assert_eq!(evolution_place(&mut app), "Version 1 of 2", "{}", app.screen());
    app.keys(["lj"]).await;
    assert!(statusline(&mut app).contains("› a"), "{}", app.screen());
    // The one selection stays on `a`, which the full commit shows.
    app.key(KeyCode::Esc).await;
    let screen = app.screen();
    assert!(!screen.contains("evolution of"), "{screen}");
    assert!(
        evolution_place(&mut app).is_empty() && statusline(&mut app).contains("› a"),
        "the full commit:\n{screen}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_evolution_entry_that_only_describes_the_commit_shows_the_description_s_diff() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("a", Some("1\n"))]);
    repo.set_trunk(&trunk);
    let first = repo.commit(&[&trunk], "change\n", &[("a", Some("2\n"))]);
    let described = repo.describe(
        &first,
        indoc! {"
            change

            With a reason.
        "},
    );
    repo.edit(&described);
    let mut app = TestApp::launch(repo.root()).await;

    // The newest entry only rewrote the description, which shows as a diff, without files.
    app.keys(["se"]).await;
    let screen = app.screen();
    assert!(evolution_place(&mut app) == "Version 2 of 2", "{screen}");
    assert!(
        screen.line_with("+With a reason.").is_some() && screen.line_with(" change").is_some(),
        "{screen}"
    );
    assert!(!shows_entry(&screen, "a"), "{screen}");
    // The header's counts of added and removed lines include the description's lines.
    assert!(
        screen
            .line_with("Diff · Version 2 of 2")
            .is_some_and(|title| title.contains("+  2 −  0")),
        "{screen}"
    );

    // The entry before created the change with its file, and the description that it had then, unchanged.
    app.keys(["j"]).await;
    let screen = app.screen();
    assert!(shows_entry(&screen, "a"), "{screen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_version_that_the_panes_show_survives_a_write_to_the_working_copy() {
    let mut repo = rewritten_commit();
    let rewritten = repo.working_copy();
    let top = repo.commit(&[&rewritten], "top", &[("c", Some("c\n"))]);
    repo.edit(&top);
    let mut app = TestApp::launch(repo.root()).await;

    // The older commit, and the older of its two versions.
    app.keys(["j"]).await;
    app.keys(["se"]).await;
    app.keys(["j"]).await;
    let before = app.screen();
    assert!(evolution_place(&mut app) == "Version 1 of 2", "{before}");

    // The agent writes a file of the working-copy commit, which is another commit.
    repo.write("d", "d\n");
    app.wait_for_event(|event| matches!(event, Event::StackLoaded(_))).await;
    let after = app.screen();

    assert!(
        evolution_place(&mut app) == "Version 1 of 2",
        "before the write:\n{before}\nafter the write:\n{after}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_version_shows_the_diff_of_each_file_that_changes_the_same_way() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("a", Some("1\n"))]);
    repo.set_trunk(&trunk);
    let first = repo.commit(&[&trunk], "change", &[("a", Some("2\n"))]);
    // The two files have the same versions, so one diff arrives for both.
    let rewritten = repo.rewrite(&first, &[("b", Some("same\n")), ("c", Some("same\n"))]);
    repo.edit(&rewritten);
    let mut app = TestApp::launch(repo.root()).await;

    app.keys(["se"]).await;
    let screen = app.screen();
    assert!(evolution_place(&mut app) == "Version 2 of 2", "{screen}");
    assert_eq!(
        screen.to_string().lines().filter(|line| line.contains("+same")).count(),
        2,
        "{screen}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_evolution_skips_the_entries_that_leave_the_diff_alone() {
    let mut repo = rewritten_commit();
    let rewritten = repo.working_copy();
    // A rebase onto a commit that changes another file leaves the change's own diff as it was.
    let other = repo.commit(&[&repo.find("trunk")], "other", &[("c", Some("c\n"))]);
    let rebased = repo.rebase(&rewritten, &other);
    repo.edit(&rebased);
    let mut app = TestApp::launch(repo.root()).await;

    app.keys(["se"]).await;
    let screen = app.screen();
    assert!(evolution_place(&mut app) == "Version 2 of 2", "{screen}");
    assert!(
        shows_entry(&screen, "b") && !shows_entry(&screen, "a"),
        "the rewrite that added `b`:\n{screen}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_snapshot_adds_a_version_and_the_evolution_list_stays_on_the_shown_one() {
    let repo = rewritten_commit();
    let mut app = TestApp::launch(repo.root()).await;

    // The older of the two versions, which changed `a`.
    app.keys(["se"]).await;
    app.keys(["j"]).await;
    assert!(evolution_place(&mut app) == "Version 1 of 2", "{}", app.screen());

    // The agent writes a file of the commit, which jujuba's snapshot adds as the newest version.
    repo.write("c", "c\n");
    app.wait_for_event(|event| matches!(event, Event::StackLoaded(_))).await;
    let screen = app.screen();
    assert!(evolution_place(&mut app) == "Version 1 of 3", "{screen}");
    assert!(shows_entry(&screen, "a") && !shows_entry(&screen, "c"), "{screen}");

    // The newest version is the snapshot, which added `c`.
    app.keys(["kk"]).await;
    let screen = app.screen();
    assert!(evolution_place(&mut app) == "Version 3 of 3", "{screen}");
    assert!(shows_entry(&screen, "c"), "{screen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn after_r_reviews_the_rewritten_commit_its_evolution_has_no_change_since_the_review() {
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let (_repo, mut app) = rewritten_after_the_review(state_dir.path()).await;

    // The user reviews the rewritten commit too, so the reviewed version is the newest one.
    app.keys(["r"]).await;
    app.keys(["se"]).await;

    let place = evolution_place(&mut app);
    assert!(place == "Version 2 of 2 ✓", "{}", app.screen());
}

/// A repository whose one commit the user reviewed, then the agent added `b.rs` to, with the app open on it.
async fn rewritten_after_the_review(state_dir: &Path) -> (TestRepo, TestApp) {
    let mut repo = one_file("a.rs", "fn a() {}\n");
    let reviewed = repo.working_copy();
    let mut app = TestApp::launch_in(repo.root(), state_dir).await;
    app.keys(["r"]).await;

    let rewritten = repo.rewrite(&reviewed, &[("b.rs", Some("fn b() {}\n"))]);
    repo.edit(&rewritten);
    app.wait_until(|screen| screen.contains("b.rs")).await;
    app.settle().await;

    (repo, app)
}

#[tokio::test(flavor = "multi_thread")]
async fn r_on_a_file_that_shows_its_diff_before_a_rewrite_records_no_reviewed_version() {
    let repo = one_file("a.rs", "fn a() {}\n");
    let _commit = repo.working_copy();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["lj"]).await;

    // The agent rewrites the file, and the test holds its new diff back, so the file shows its diff before the rewrite
    // when `r` marks it.
    repo.write("a.rs", "fn a() { changed(); }\n");
    let held = reload_holding_diffs(&mut app).await;
    key_ahead(&mut app, KeyCode::Char('r'));
    for event in held {
        app.handle(event);
    }
    app.settle().await;

    // The user saw no part of the newest version.
    app.keys(["Hse"]).await;
    assert_eq!(evolution_place(&mut app), "Version 2 of 2", "{}", app.screen());
}

/// The version that the panes show survives a restart, also the change since the review, which has no entry in the
/// evolution list.
#[rstest]
#[case::since_the_review("", "Since your review")]
#[case::older_version("jj", "Version 1 of 2 ✓")]
#[tokio::test(flavor = "multi_thread")]
async fn the_shown_version_survives_a_restart(#[case] keys: &str, #[case] place: &str) {
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let (repo, mut app) = rewritten_after_the_review(state_dir.path()).await;
    app.keys(["se"]).await;
    app.keys([keys]).await;
    app.key(KeyCode::Enter).await;
    assert_eq!(evolution_place(&mut app), place, "{}", app.screen());
    let mut app = restart(app, repo.root(), state_dir.path()).await;

    assert_eq!(evolution_place(&mut app), place, "{}", app.screen());
}

/// A restart restores the change since the review also when the marks of its commit, which hold the reviewed
/// version, arrive after the rest of the start.
#[tokio::test(flavor = "multi_thread")]
async fn the_change_since_the_review_survives_a_restart_whose_marks_arrive_last() {
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let (repo, mut app) = rewritten_after_the_review(state_dir.path()).await;
    app.keys(["se"]).await;
    app.key(KeyCode::Enter).await;
    app.close().await;

    let mut app = TestApp::start(TestApp::options(repo.root(), state_dir.path()));
    let mut held = Vec::new();
    loop {
        let event = if !app.session.is_idle() {
            match tokio::time::timeout(TIMEOUT, app.session.next_event_or_idle())
                .await
                .expect("the app is idle in time")
            {
                Some(event) => event,
                None => continue,
            }
        } else if app.session.awaits_timer() {
            app.session.skip_to_next_timer().expect("the app waits for a timer")
        } else {
            break;
        };
        if matches!(event, Event::ChangesLoaded(_)) {
            held.push(event);
        } else {
            app.handle(event);
        }
    }
    assert!(!held.is_empty(), "the app loads the marks of the stack's changes");
    for event in held {
        app.handle(event);
    }
    app.settle().await;

    assert_eq!(evolution_place(&mut app), "Since your review", "{}", app.screen());
}

#[tokio::test(flavor = "multi_thread")]
async fn se_shows_what_the_agent_changed_since_the_review() {
    let mut repo = one_file("a.rs", "fn a() {}\n");
    let reviewed = repo.working_copy();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["ljlr"]).await;
    // Return to the reviewed file so the evolution diff opens on a file.
    app.keys(["hjl"]).await;

    // The agent adds a file to the reviewed change.
    let rewritten = repo.rewrite(&reviewed, &[("b.rs", Some("fn b() {}\n"))]);
    repo.edit(&rewritten);
    app.wait_until(|screen| screen.contains("b.rs")).await;
    app.settle().await;

    // The evolution list starts with the change since the review, and goes on with the evolution, where the reviewed
    // version has a check mark.
    app.keys(["se"]).await;
    let screen = app.screen();
    assert_eq!(evolution_place(&mut app), "Since your review", "{screen}");
    assert!(
        screen.contains("+fn b() {}") && !screen.contains("+fn a() {}"),
        "{screen}"
    );
    app.keys(["jj"]).await;
    assert_eq!(evolution_place(&mut app), "Version 1 of 2 ✓", "{}", app.screen());
    // Back to the change since the review.
    app.keys(["kk"]).await;

    // The list of unreviewed hunks shows the same change for its hunk.
    app.key(KeyCode::Esc).await;
    app.key(KeyCode::Esc).await;
    app.keys(["suse"]).await;
    assert_eq!(evolution_place(&mut app), "Since your review", "{}", app.screen());
    assert_ne!(
        focused_title(&mut app).as_deref(),
        Some("Unreviewed"),
        "{}",
        app.screen()
    );
    // The evolution list opened over the unreviewed list, so the first `esc` returns to the unreviewed list, and the
    // second to where that list opened.
    app.key(KeyCode::Esc).await;

    // A snapshot of the working copy has the ID of the commit that it amends, but isn't the reviewed version.
    app.key(KeyCode::Esc).await;
    repo.write("c.rs", "fn c() {}\n");
    app.wait_until(|screen| screen.contains("c.rs")).await;
    app.settle().await;
    app.keys(["se"]).await;
    app.keys(["j"]).await;
    assert_eq!(evolution_place(&mut app), "Version 3 of 3", "{}", app.screen());
}

#[tokio::test(flavor = "multi_thread")]
async fn since_your_review_shows_a_new_description() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    repo.set_trunk(&trunk);
    let reviewed = repo.commit(&[&trunk], "first draft\n", &[("a.rs", Some("fn a() {}\n"))]);
    repo.edit(&reviewed);
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["su"]).await;
    app.keys(["rr"]).await;

    let described = repo.describe(&reviewed, "final words\n");
    repo.edit(&described);
    app.wait_for("1 description changed since your review").await;
    app.settle().await;

    app.keys(["se"]).await;
    let screen = app.screen();
    assert!(
        screen
            .line_with("┌ Diff")
            .is_some_and(|title| title.contains("Since your review")),
        "{screen}"
    );
    assert!(
        screen.line_with("-first draft").is_some() && screen.line_with("+final words").is_some(),
        "{screen}"
    );
    assert!(!shows_entry(&screen, "a.rs"), "{screen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_review_round_trip_sends_comments_and_shows_what_the_agent_changed() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("a.rs", Some(&lines(&[])))]);
    repo.set_trunk(&trunk);
    let older = repo.commit(&[&trunk], "older", &[("a.rs", Some(&lines(&[(2, "two")])))]);
    let newer = repo.commit(&[&older], "newer", &[("b.rs", Some("fn b() {}\n"))]);
    repo.edit(&newer);
    let mut app = TestApp::launch(repo.root()).await;

    // The reviewer writes a comment on the older commit's hunk, marks every commit, and sends the comment.
    app.keys(["jljl"]).await;
    write_comment(&mut app, "Spell out the number.").await;
    app.keys(["H%r"]).await;
    let screen = app.screen();
    assert!(screen.pane("Stack").header.contains(" 4/4"), "{screen}");
    app.keys(["sc%y"]).await;
    assert!(
        app.yanked()
            .last()
            .is_some_and(|yanked| yanked.contains("Spell out the number.")),
        "{:?}",
        app.yanked()
    );
    app.key(KeyCode::Enter).await;
    app.keys(["j"]).await;
    assert!(
        app.screen().contains("┃ Sent · Spell out the number."),
        "{}",
        app.screen()
    );

    // The agent edits the older commit and changes the hunk under the comment, and jj rebases the newer commit onto it.
    let rewritten = repo.rewrite(&older, &[("a.rs", Some(&lines(&[(2, "TWO")])))]);
    repo.edit(&rewritten);
    app.wait_for("1 hunk changed since your review").await;
    app.settle().await;

    // The unreviewed hunk shows what changed since the review.
    app.keys(["su"]).await;
    app.keys(["se"]).await;
    let screen = app.screen();
    assert!(
        screen
            .line_with("┌ Diff")
            .is_some_and(|title| title.contains("Since your review")),
        "{screen}"
    );
    assert!(screen.contains("-two") && screen.contains("+TWO"), "{screen}");

    // The sent comment says that the code under it changed, and `d` deletes it, and `r` marks the new hunk.
    app.key(KeyCode::Esc).await;
    app.key(KeyCode::Esc).await;
    app.keys(["sc"]).await;
    assert!(
        app.screen().contains("Sent · lines changed · Spell out the number."),
        "{}",
        app.screen()
    );
    app.keys(["d"]).await;
    app.key(KeyCode::Enter).await;
    assert_eq!(
        app.screen().pane("Comments").header,
        "Comments · 0/0",
        "{}",
        app.screen()
    );
    // `r` on the list's last hunk leaves the list without items.
    app.keys(["sur"]).await;
    assert!(
        statusline(&mut app).contains("Nothing left to review"),
        "{}",
        app.screen()
    );
    app.key(KeyCode::Esc).await;
    app.keys(["h"]).await;
    assert!(app.screen().pane("Stack").header.contains(" 4/4 "), "{}", app.screen());

    // The agent edits the working copy without running jj, so jj records no new version, and the change since the
    // review is that of the snapshot.
    repo.write("a.rs", &lines(&[(2, "THREE")]));
    app.wait_for("changed since your review").await;
    app.settle().await;
    app.keys(["su"]).await;
    app.keys(["se"]).await;
    let screen = app.screen();
    assert!(
        screen
            .line_with("┌ Diff")
            .is_some_and(|title| title.contains("Since your review")),
        "{screen}"
    );
    assert!(screen.contains("-TWO") && screen.contains("+THREE"), "{screen}");
}

/// A stack of three commits, newest first: `fresh`, which the user never reviewed, and `newer` and `older`, which the
/// user reviewed. Then the agent rewrote each commit: `older` twice, which changed `a.rs` and then added `z.rs`, and
/// `newer` and `fresh` once, which added `c.rs` and `e.rs`. The app is open with the selection on `older`.
async fn rewritten_after_the_review_of_two_commits(state_dir: &Path) -> (TestRepo, TestApp) {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("a.rs", Some(&lines(&[])))]);
    repo.set_trunk(&trunk);
    let older = repo.commit(&[&trunk], "older", &[("a.rs", Some(&lines(&[(2, "two")])))]);
    let newer = repo.commit(&[&older], "newer", &[("b.rs", Some("fn b() {}\n"))]);
    repo.edit(&newer);
    let mut app = TestApp::launch_in(repo.root(), state_dir).await;
    app.resize(160, 40);
    app.keys(["H%r"]).await;

    let older = repo.rewrite(&older, &[("a.rs", Some(&lines(&[(2, "TWO")])))]);
    repo.rewrite(&older, &[("z.rs", Some("fn z() {}\n"))]);
    let newer = repo.rewrite(&repo.find("newer"), &[("c.rs", Some("fn c() {}\n"))]);
    let fresh = repo.commit(&[&newer], "fresh", &[("d.rs", Some("fn d() {}\n"))]);
    let fresh = repo.rewrite(&fresh, &[("e.rs", Some("fn e() {}\n"))]);
    repo.edit(&fresh);
    app.wait_until(|screen| screen.contains("fresh")).await;
    app.settle().await;
    press(&mut app, "zg\x1bjj").await;
    assert!(focused_commit_row(&mut app).contains("older"), "{}", app.screen());

    (repo, app)
}

/// `[` walks from the full commit to the change since the review, then through the versions to the oldest one, and `]`
/// walks back. Neither goes past its end. In the second commit, whose newest version added `c.rs` to the reviewed
/// version, as the change since the review does, the walk shows that change once. Without a review, as in the first
/// commit, the newest version comes right after the full commit.
#[rstest]
#[case::reviewed("", &["Since your review", "Version 3 of 3", "Version 2 of 3", "Version 1 of 3 ✓"])]
#[case::newest_version_since_the_review("k", &["Since your review", "Version 1 of 2 ✓"])]
#[case::never_reviewed("kk", &["Version 2 of 2", "Version 1 of 2"])]
#[tokio::test(flavor = "multi_thread")]
async fn brackets_walk_from_the_full_commit_through_the_versions(#[case] keys: &str, #[case] places: &[&str]) {
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let (_repo, mut app) = rewritten_after_the_review_of_two_commits(state_dir.path()).await;
    app.keys([keys]).await;

    let mut walked = Vec::new();
    for _ in places {
        app.keys(["["]).await;
        walked.push(evolution_place(&mut app));
    }
    assert_eq!(walked, places, "{}", app.screen());
    app.keys(["["]).await;
    assert!(
        statusline(&mut app).contains("`[` has no older version to go to"),
        "{}",
        app.screen()
    );
    assert_eq!(evolution_place(&mut app), places[places.len() - 1], "{}", app.screen());

    let mut walked = Vec::new();
    for _ in places {
        app.keys(["]"]).await;
        walked.push(evolution_place(&mut app));
    }
    let back = places.iter().rev().skip(1).copied().chain([""]).collect::<Vec<_>>();
    assert_eq!(walked, back, "{}", app.screen());
    app.keys(["]"]).await;
    assert!(
        statusline(&mut app).contains("`]` has no newer version to go to"),
        "{}",
        app.screen()
    );
}

/// `{` goes to the version that the change since the review starts from: the reviewed one, or the oldest one of a
/// commit that the user never reviewed. `[` and `]` walk on from there, and `}` goes back to the full commit.
#[rstest]
#[case::reviewed("", "Version 1 of 3 ✓", "Version 2 of 3")]
#[case::never_reviewed("kk", "Version 1 of 2", "Version 2 of 2")]
#[tokio::test(flavor = "multi_thread")]
async fn braces_go_to_the_reviewed_version_and_back_to_the_full_commit(
    #[case] keys: &str,
    #[case] base: &str,
    #[case] newer: &str,
) {
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let (_repo, mut app) = rewritten_after_the_review_of_two_commits(state_dir.path()).await;
    app.keys([keys]).await;

    app.keys(["{"]).await;
    assert_eq!(evolution_place(&mut app), base, "{}", app.screen());
    app.keys(["]"]).await;
    assert_eq!(evolution_place(&mut app), newer, "{}", app.screen());

    app.keys(["}"]).await;
    assert_eq!(evolution_place(&mut app), "", "{}", app.screen());
    app.keys(["}"]).await;
    assert!(
        statusline(&mut app).contains("`}` works only on a version"),
        "{}",
        app.screen()
    );
}

/// The change since the review and the reviewed version are the same kind of version in every commit, so they stay
/// when the selection moves to another commit. A numbered version belongs to its commit, so the next one shows in full.
#[rstest]
#[case::since_review("[", ["Since your review", ""])]
#[case::reviewed_version("{", ["Version 1 of 2 ✓", "Version 1 of 2"])]
#[case::numbered_version("[[", ["", ""])]
#[tokio::test(flavor = "multi_thread")]
async fn a_version_stays_the_same_kind_of_version_on_another_commit(#[case] keys: &str, #[case] places: [&str; 2]) {
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let (_repo, mut app) = rewritten_after_the_review_of_two_commits(state_dir.path()).await;
    app.keys([keys]).await;

    let mut shown = Vec::new();
    for _ in 0..2 {
        app.keys(["k"]).await;
        shown.push(evolution_place(&mut app));
    }

    assert_eq!(shown, places, "{}", app.screen());
}

/// The files pane keeps its selected file in the version, by its path.
#[tokio::test(flavor = "multi_thread")]
async fn a_version_keeps_the_file_that_the_files_pane_selects() {
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let (_repo, mut app) = rewritten_after_the_review_of_two_commits(state_dir.path()).await;
    press(&mut app, "lze\x1b").await;
    assert!(focus_path(&mut app).ends_with("› z.rs"), "{}", app.screen());

    app.keys(["["]).await;

    assert_eq!(evolution_place(&mut app), "Since your review", "{}", app.screen());
    assert!(focus_path(&mut app).ends_with("› z.rs"), "{}", app.screen());
}

/// The unreviewed list's cursor keeps showing the change since the review of each item's commit, and the full commit
/// of the item of `fresh`, which has no review.
#[tokio::test(flavor = "multi_thread")]
async fn the_unreviewed_list_keeps_the_change_since_the_review_across_its_items() {
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let (_repo, mut app) = rewritten_after_the_review_of_two_commits(state_dir.path()).await;
    app.keys(["su"]).await;
    app.keys(["["]).await;

    let mut shown = vec![(focus_path(&mut app), evolution_place(&mut app))];
    for _ in 0..3 {
        app.keys(["j"]).await;
        shown.push((focus_path(&mut app), evolution_place(&mut app)));
    }

    let shown = shown
        .iter()
        .map(|(path, place)| format!("{} {place}", path.split(" › ").nth(1).unwrap_or_default()))
        .collect_vec();
    assert_eq!(
        shown,
        [
            "a.rs Since your review",
            "z.rs Since your review",
            "c.rs Since your review",
            "description "
        ],
        "{}",
        app.screen()
    );
}

/// The unreviewed list's items are hunks and descriptions of the full commit, which `r` marks whatever version the
/// panes show. The mark records the version that the stack shows as the reviewed one, so the commit has no change since
/// the review left, and the panes show the next item in the full commit.
#[tokio::test(flavor = "multi_thread")]
async fn r_in_the_unreviewed_list_marks_the_item_while_a_version_shows() {
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let (_repo, mut app) = rewritten_after_the_review_of_two_commits(state_dir.path()).await;
    app.keys(["su"]).await;
    app.keys(["["]).await;
    assert_eq!(evolution_place(&mut app), "Since your review", "{}", app.screen());

    app.keys(["r"]).await;

    assert_eq!(
        app.screen().pane("Unreviewed").header,
        "Unreviewed · 1/5",
        "{}",
        app.screen()
    );
    assert!(focus_path(&mut app).ends_with("› z.rs › hunk 1/1"), "{}", app.screen());
    assert_eq!(evolution_place(&mut app), "", "{}", app.screen());
}

/// `enter` in the unreviewed list goes to the item in the full commit, whose hunk it is.
#[tokio::test(flavor = "multi_thread")]
async fn enter_in_the_unreviewed_list_goes_to_the_item_in_the_full_commit() {
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let (_repo, mut app) = rewritten_after_the_review_of_two_commits(state_dir.path()).await;
    app.keys(["su"]).await;
    app.keys(["["]).await;
    assert_eq!(evolution_place(&mut app), "Since your review", "{}", app.screen());

    app.key(KeyCode::Enter).await;

    assert_eq!(evolution_place(&mut app), "", "{}", app.screen());
    assert_ne!(
        focused_title(&mut app).as_deref(),
        Some("Unreviewed"),
        "{}",
        app.screen()
    );
    assert!(focus_path(&mut app).ends_with("› a.rs › hunk 1/1"), "{}", app.screen());
}
