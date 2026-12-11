use std::{assert_matches, path::Path};

use crossterm::event::KeyCode;
use diff::RowKind;
use indoc::indoc;
use itertools::Itertools as _;
use keymap::{Key, ListKind};
use model::RepoPath;
use repo_fixture::TestRepo;
use review::Progress;
use rstest::rstest;
use tempfile::TempDir;

use super::{TIMEOUT, TestApp, support::*};
use crate::{
    Emptied, Event, EvolutionPlace, Focused, Info, Notice, Options, Pane, Place, ReviewRange, Unavailability, Warning,
    models::{FilesLine, PaneModel, PathStep},
};

/// Whether the files pane currently lists `path`.
fn files_lists(app: &TestApp, path: &str) -> bool {
    app.files_pane()
        .lines()
        .any(|line| matches!(line, FilesLine::File { path: listed, .. } if listed.as_ref() == path))
}

/// `[` shows the versions of a commit, newest first, numbered from the oldest, each with the files that it changed.
/// Marks belong to the full commit, so `r` doesn't mark a version, and `esc` shows the full commit with the selection
/// where it was in the version.
#[tokio::test(flavor = "multi_thread")]
async fn brackets_show_the_versions_of_a_commit_and_esc_shows_the_full_commit() {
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

    // The newest version is the rewrite, which only added `b`.
    app.keys(["["]).await;
    assert_eq!(
        app.selection().version,
        Some(EvolutionPlace::Version {
            number: 2,
            recorded: 2,
            reviewed: false,
        })
    );
    assert!(files_lists(&app, "b") && !files_lists(&app, "a"));

    // The older version created the change, which changed `a`.
    app.keys(["["]).await;
    assert_eq!(
        app.selection().version,
        Some(EvolutionPlace::Version {
            number: 1,
            recorded: 2,
            reviewed: false,
        })
    );
    assert!(files_lists(&app, "a"));

    app.keys(["r"]).await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unavailable(
            pressed,
            Unavailability::Only(Place::FullCommit)
        ))) if *pressed == Key::char('r')
    );

    app.keys(["H", "l", "j"]).await;
    assert_eq!(
        app.selection().head.after_commit(),
        [PathStep::File(RepoPath::new("a"))]
    );
    app.keys(["<esc>"]).await;
    assert_eq!(app.selection().version, None);
    assert_eq!(
        app.selection().head.after_commit(),
        [PathStep::File(RepoPath::new("a"))]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_evolution_entry_that_only_describes_the_commit_shows_the_description_s_diff() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[("a", Some("1\n"))]);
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

    // The newest version only rewrote the description, which shows as a diff, without files.
    app.keys(["["]).await;
    assert_eq!(
        app.selection().version,
        Some(EvolutionPlace::Version {
            number: 2,
            recorded: 2,
            reviewed: false,
        })
    );
    let texts = app.diff_texts();
    assert!(
        texts
            .iter()
            .any(|line| matches!(line.kind, RowKind::Added { .. }) && line.text == "With a reason.")
            && texts
                .iter()
                .any(|line| matches!(line.kind, RowKind::Context { .. }) && line.text == "change"),
        "{texts:?}"
    );
    assert!(!files_lists(&app, "a"));
    // The header's counts of added and removed lines include the description's lines.
    assert_eq!(app.diff_pane().header().lines, Some((2, 0)));

    // The version before created the change with its file, and the description that it had then, unchanged.
    app.keys(["["]).await;
    assert!(files_lists(&app, "a"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_version_that_the_panes_show_survives_a_write_to_the_working_copy() {
    let mut repo = rewritten_commit();
    let rewritten = repo.working_copy();
    let top = repo.commit(&[&rewritten], "top", &[("c", Some("c\n"))]);
    repo.edit(&top);
    let mut app = TestApp::launch(repo.root()).await;

    app.keys([
        // Select the older commit and show its older version.
        "j", "[[",
    ])
    .await;
    assert_eq!(
        app.selection().version,
        Some(EvolutionPlace::Version {
            number: 1,
            recorded: 2,
            reviewed: false,
        })
    );

    // The agent writes a file of the working-copy commit, which is another commit.
    repo.write("d", "d\n");
    app.wait_for_event(|event| matches!(event, Event::StackLoaded(_))).await;

    assert_eq!(
        app.selection().version,
        Some(EvolutionPlace::Version {
            number: 1,
            recorded: 2,
            reviewed: false,
        })
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_version_shows_the_diff_of_each_file_that_changes_the_same_way() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[("a", Some("1\n"))]);
    repo.set_trunk(&trunk);
    let first = repo.commit(&[&trunk], "change", &[("a", Some("2\n"))]);
    // The two files have the same versions, so one diff arrives for both.
    let rewritten = repo.rewrite(&first, &[("b", Some("same\n")), ("c", Some("same\n"))]);
    repo.edit(&rewritten);
    let mut app = TestApp::launch(repo.root()).await;

    app.keys(["["]).await;
    assert_eq!(
        app.selection().version,
        Some(EvolutionPlace::Version {
            number: 2,
            recorded: 2,
            reviewed: false,
        })
    );
    let added = app
        .diff_texts()
        .into_iter()
        .filter(|line| matches!(line.kind, RowKind::Added { .. }) && line.text == "same")
        .count();
    assert_eq!(added, 2);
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

    app.keys(["["]).await;
    assert_eq!(
        app.selection().version,
        Some(EvolutionPlace::Version {
            number: 2,
            recorded: 2,
            reviewed: false,
        })
    );
    assert!(files_lists(&app, "b") && !files_lists(&app, "a"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_snapshot_adds_a_version_and_the_panes_stay_on_the_shown_one() {
    let repo = rewritten_commit();
    let mut app = TestApp::launch(repo.root()).await;

    app.keys([
        // Show the older of the two versions, which changed `a`.
        "[[",
    ])
    .await;
    assert_eq!(
        app.selection().version,
        Some(EvolutionPlace::Version {
            number: 1,
            recorded: 2,
            reviewed: false,
        })
    );

    // The agent writes a file of the commit, which jujuba's snapshot adds as the newest version.
    repo.write("c", "c\n");
    app.wait_for_event(|event| matches!(event, Event::StackLoaded(_))).await;
    assert_eq!(
        app.selection().version,
        Some(EvolutionPlace::Version {
            number: 1,
            recorded: 3,
            reviewed: false,
        })
    );
    assert!(files_lists(&app, "a") && !files_lists(&app, "c"));

    // The newest version is the snapshot, which added `c`.
    app.keys(["]]"]).await;
    assert_eq!(
        app.selection().version,
        Some(EvolutionPlace::Version {
            number: 3,
            recorded: 3,
            reviewed: false,
        })
    );
    assert!(files_lists(&app, "c"));
}

#[tokio::test(flavor = "multi_thread")]
async fn after_r_reviews_the_rewritten_commit_its_evolution_has_no_change_since_the_review() {
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let (_repo, mut app) = rewritten_after_the_review(state_dir.path()).await;

    app.keys([
        // Review the rewritten commit too, then show its newest version.
        "r", "[",
    ])
    .await;

    assert_eq!(
        app.selection().version,
        Some(EvolutionPlace::Version {
            number: 2,
            recorded: 2,
            reviewed: true,
        })
    );
}

/// A repository whose one commit the user reviewed, then the agent added `b.rs` to, with the app open on it.
async fn rewritten_after_the_review(state_dir: &Path) -> (TestRepo, TestApp) {
    let mut repo = one_file("a.rs", "fn a() {}\n");
    let reviewed = repo.working_copy();
    let mut app = TestApp::launch_in(repo.root(), state_dir).await;
    app.keys(["r"]).await;

    let rewritten = repo.rewrite(&reviewed, &[("b.rs", Some("fn b() {}\n"))]);
    repo.edit(&rewritten);
    app.wait_until_state(|app| files_lists(app, "b.rs")).await;
    app.settle().await;

    (repo, app)
}

#[tokio::test(flavor = "multi_thread")]
async fn r_on_a_file_that_shows_its_diff_before_a_rewrite_records_no_reviewed_version() {
    let repo = one_file("a.rs", "fn a() {}\n");
    let _commit = repo.working_copy();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["l", "j"]).await;

    // The agent rewrites the file, and the test holds its new diff back, so the file shows its diff before the rewrite
    // when `r` marks it.
    repo.write("a.rs", "fn a() { changed(); }\n");
    let held = app.reload_holding_diffs().await;
    app.key_ahead(KeyCode::Char('r'));

    for event in held {
        app.handle(event);
    }

    app.settle().await;

    // The user saw no part of the newest version.
    app.keys(["H", "["]).await;
    assert_eq!(
        app.selection().version,
        Some(EvolutionPlace::Version {
            number: 2,
            recorded: 2,
            reviewed: false,
        })
    );
}

/// The version that the panes show survives a restart, also the change since the review, which is no recorded version.
#[rstest]
#[case::since_the_review("[", EvolutionPlace::SinceReview)]
#[case::older_version("[[", EvolutionPlace::Version { number: 1, recorded: 2, reviewed: true })]
#[tokio::test(flavor = "multi_thread")]
async fn the_shown_version_survives_a_restart(#[case] keys: &str, #[case] place: EvolutionPlace) {
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let (repo, mut app) = rewritten_after_the_review(state_dir.path()).await;
    app.keys([keys]).await;
    assert_eq!(app.selection().version, Some(place));
    let app = app.restart(repo.root(), state_dir.path()).await;

    assert_eq!(app.selection().version, Some(place));
}

/// A restart restores the change since the review also when the marks of its commit, which hold the reviewed
/// version, arrive after the rest of the start.
#[tokio::test(flavor = "multi_thread")]
async fn the_change_since_the_review_survives_a_restart_whose_marks_arrive_last() {
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let (repo, mut app) = rewritten_after_the_review(state_dir.path()).await;
    app.keys(["["]).await;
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

    assert_eq!(app.selection().version, Some(EvolutionPlace::SinceReview));
}

#[tokio::test(flavor = "multi_thread")]
async fn brackets_show_what_the_agent_changed_since_the_review() {
    let mut repo = one_file("a.rs", "fn a() {}\n");
    let reviewed = repo.working_copy();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys([
        // Enter the hunk of `a.rs` and mark it reviewed.
        "l", "j", "l", "r", // Return to the reviewed file so the evolution diff opens on a file.
        "h", "j", "l",
    ])
    .await;

    // The agent adds a file to the reviewed change.
    let rewritten = repo.rewrite(&reviewed, &[("b.rs", Some("fn b() {}\n"))]);
    repo.edit(&rewritten);
    app.wait_until_state(|app| files_lists(app, "b.rs")).await;
    app.settle().await;

    // `[` starts with the change since the review.
    app.keys(["["]).await;
    assert_eq!(app.selection().version, Some(EvolutionPlace::SinceReview));
    let added = app
        .diff_texts()
        .into_iter()
        .filter(|line| matches!(line.kind, RowKind::Added { .. }))
        .map(|line| line.text)
        .collect_vec();
    assert!(
        added.contains(&"fn b() {}") && !added.contains(&"fn a() {}"),
        "{added:?}"
    );

    // The newest version is the same change as the change since the review, so the next `[` skips it and goes to the
    // reviewed version, which has a check mark.
    app.keys(["["]).await;
    assert_eq!(
        app.selection().version,
        Some(EvolutionPlace::Version {
            number: 1,
            recorded: 2,
            reviewed: true,
        })
    );

    // A snapshot of the working copy has the ID of the commit that it amends, but isn't the reviewed version.
    app.keys(["}"]).await;
    repo.write("c.rs", "fn c() {}\n");
    app.wait_until_state(|app| files_lists(app, "c.rs")).await;
    app.settle().await;
    app.keys(["[["]).await;
    assert_eq!(
        app.selection().version,
        Some(EvolutionPlace::Version {
            number: 3,
            recorded: 3,
            reviewed: false,
        })
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn since_your_review_shows_a_new_description() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[]);
    repo.set_trunk(&trunk);
    let reviewed = repo.commit(&[&trunk], "first draft\n", &[("a.rs", Some("fn a() {}\n"))]);
    repo.edit(&reviewed);
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["sr", "rr", "<esc>"]).await;

    let described = repo.describe(&reviewed, "final words\n");
    repo.edit(&described);
    app.wait_until_state(|app| {
        matches!(
            app.notice(),
            Some(Notice::Info(Info::Unreviewed(count))) if count.descriptions == 1 && count.hunks == 0
        )
    })
    .await;
    app.settle().await;

    app.keys(["["]).await;
    assert_eq!(app.selection().version, Some(EvolutionPlace::SinceReview));
    let texts = app.diff_texts();
    assert!(
        texts
            .iter()
            .any(|line| matches!(line.kind, RowKind::Removed { .. }) && line.text == "first draft")
            && texts
                .iter()
                .any(|line| matches!(line.kind, RowKind::Added { .. }) && line.text == "final words"),
        "{texts:?}"
    );
    assert!(!files_lists(&app, "a.rs"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_review_round_trip_sends_comments_and_shows_what_the_agent_changed() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[("a.rs", Some(&lines(&[])))]);
    repo.set_trunk(&trunk);
    let older = repo.commit(&[&trunk], "older", &[("a.rs", Some(&lines(&[(2, "two")])))]);
    let newer = repo.commit(&[&older], "newer", &[("b.rs", Some("fn b() {}\n"))]);
    repo.edit(&newer);
    let mut app = TestApp::launch(repo.root()).await;

    // The reviewer writes a comment on the older commit's hunk, marks every commit, and sends the comment.
    app.keys(["j", "l", "j", "l"]).await;
    app.write_comment("Spell out the number.").await;
    app.keys(["H", "%", "r"]).await;
    assert_eq!(app.review_progress(), Progress::known(4, 4));
    app.keys(["sc", "%", "y"]).await;
    assert!(
        app.yanked()
            .last()
            .is_some_and(|yanked| yanked.contains("Spell out the number.")),
        "{:?}",
        app.yanked()
    );
    app.keys(["<enter>", "j"]).await;
    assert!(
        app.comments()
            .any(|model| model.comment.body.as_ref() == "Spell out the number." && model.comment.yanked)
    );

    // The agent edits the older commit and changes the hunk under the comment, and jj rebases the newer commit onto it.
    let rewritten = repo.rewrite(&older, &[("a.rs", Some(&lines(&[(2, "TWO")])))]);
    repo.edit(&rewritten);
    app.wait_until_state(|app| {
        matches!(
            app.notice(),
            Some(Notice::Info(Info::Unreviewed(count))) if count.descriptions == 0 && count.hunks == 1
        )
    })
    .await;
    app.settle().await;

    // The unreviewed hunk's commit shows what changed since the review.
    app.keys(["sr", "<enter>", "["]).await;
    assert_eq!(app.selection().version, Some(EvolutionPlace::SinceReview));
    let texts = app.diff_texts();
    assert!(
        texts
            .iter()
            .any(|line| matches!(line.kind, RowKind::Removed { .. }) && line.text == "two")
            && texts
                .iter()
                .any(|line| matches!(line.kind, RowKind::Added { .. }) && line.text == "TWO"),
        "{texts:?}"
    );

    // The yanked comment says that the code under it changed, and `d` deletes it, and `r` marks the new hunk.
    app.keys(["<esc>", "sc"]).await;
    assert!(app.comments().any(|model| {
        model.comment.body.as_ref() == "Spell out the number." && model.comment.yanked && model.is_outdated
    }));
    app.keys(["d", "<enter>"]).await;
    let header = app.list_panel().header();
    assert_eq!((header.kind, header.head, header.len), (ListKind::Comments, None, 0));

    // `r` on the list's last hunk leaves the list without items.
    app.keys(["sr", "r"]).await;
    assert_matches!(app.notice(), Some(Notice::Info(Info::Emptied(Emptied::Review))));
    app.keys(["<esc>", "h"]).await;
    assert_eq!(app.review_progress(), Progress::known(4, 4));

    // The agent edits the working copy without running jj, so jj records no new version, and the change since the
    // review is that of the snapshot.
    repo.write("a.rs", &lines(&[(2, "THREE")]));
    app.wait_until_state(|app| matches!(app.notice(), Some(Notice::Info(Info::Unreviewed(_)))))
        .await;
    app.settle().await;
    app.keys(["sr", "<enter>", "["]).await;
    assert_eq!(app.selection().version, Some(EvolutionPlace::SinceReview));
    let texts = app.diff_texts();
    assert!(
        texts
            .iter()
            .any(|line| matches!(line.kind, RowKind::Removed { .. }) && line.text == "TWO")
            && texts
                .iter()
                .any(|line| matches!(line.kind, RowKind::Added { .. }) && line.text == "THREE"),
        "{texts:?}"
    );
}

/// A stack of three commits, newest first: `fresh`, which the user never reviewed, and `newer` and `older`, which the
/// user reviewed. Then the agent rewrote each commit: `older` twice, which changed `a.rs` and then added `z.rs`, and
/// `newer` and `fresh` once, which added `c.rs` and `e.rs`. The app is open with the selection on `older`.
async fn rewritten_after_the_review_of_two_commits(state_dir: &Path) -> (TestRepo, TestApp) {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[("a.rs", Some(&lines(&[])))]);
    repo.set_trunk(&trunk);
    let older = repo.commit(&[&trunk], "older", &[("a.rs", Some(&lines(&[(2, "two")])))]);
    let newer = repo.commit(&[&older], "newer", &[("b.rs", Some("fn b() {}\n"))]);
    repo.edit(&newer);
    let mut app = TestApp::launch_in(repo.root(), state_dir).await;
    app.resize(160, 40);
    app.keys(["H", "%", "r"]).await;

    let older_id = older.change_id();
    let older = repo.rewrite(&older, &[("a.rs", Some(&lines(&[(2, "TWO")])))]);
    repo.rewrite(&older, &[("z.rs", Some("fn z() {}\n"))]);
    let newer = repo.rewrite(&repo.find("newer"), &[("c.rs", Some("fn c() {}\n"))]);
    let fresh = repo.commit(&[&newer], "fresh", &[("d.rs", Some("fn d() {}\n"))]);
    let fresh = repo.rewrite(&fresh, &[("e.rs", Some("fn e() {}\n"))]);
    repo.edit(&fresh);
    app.wait_until_state(|app| app.commit_progress("fresh").is_some()).await;
    app.settle().await;
    app.keys(["zg", "<esc>", "jj"]).await;
    assert_eq!(app.selection().head.commit(), Some(&older_id));

    (repo, app)
}

/// `[` walks from the full commit to the change since the review, then through the versions to the oldest one, and `]`
/// walks back. Neither goes past its end. In the second commit, whose newest version added `c.rs` to the reviewed
/// version, as the change since the review does, the walk shows that change once. Without a review, as in the first
/// commit, the newest version comes right after the full commit.
#[rstest]
#[case::reviewed(
    "",
    &[
        EvolutionPlace::SinceReview,
        EvolutionPlace::Version { number: 3, recorded: 3, reviewed: false },
        EvolutionPlace::Version { number: 2, recorded: 3, reviewed: false },
        EvolutionPlace::Version { number: 1, recorded: 3, reviewed: true },
    ]
)]
#[case::newest_version_since_the_review(
    "k",
    &[
        EvolutionPlace::SinceReview,
        EvolutionPlace::Version { number: 1, recorded: 2, reviewed: true },
    ]
)]
#[case::never_reviewed(
    "kk",
    &[
        EvolutionPlace::Version { number: 2, recorded: 2, reviewed: false },
        EvolutionPlace::Version { number: 1, recorded: 2, reviewed: false },
    ]
)]
#[tokio::test(flavor = "multi_thread")]
async fn brackets_walk_from_the_full_commit_through_the_versions(
    #[case] keys: &str,
    #[case] places: &[EvolutionPlace],
) {
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let (_repo, mut app) = rewritten_after_the_review_of_two_commits(state_dir.path()).await;
    app.keys([keys]).await;

    let mut walked = Vec::new();
    for _ in places {
        app.keys(["["]).await;
        walked.push(app.selection().version);
    }

    let expected = places.iter().copied().map(Some).collect_vec();
    assert_eq!(walked, expected);
    app.keys(["["]).await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unavailable(
            pressed,
            Unavailability::NoOlderVersion
        ))) if *pressed == Key::char('[')
    );
    assert_eq!(app.selection().version, Some(places[places.len() - 1]));

    let mut walked = Vec::new();
    for _ in places {
        app.keys(["]"]).await;
        walked.push(app.selection().version);
    }

    let back = places
        .iter()
        .rev()
        .skip(1)
        .copied()
        .map(Some)
        .chain([None])
        .collect_vec();
    assert_eq!(walked, back);
    app.keys(["]"]).await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unavailable(
            pressed,
            Unavailability::NoNewerVersion
        ))) if *pressed == Key::char(']')
    );
}

/// `{` goes to the version that the change since the review starts from: the reviewed one, or the oldest one of a
/// commit that the user never reviewed. `[` and `]` walk on from there, and `}` goes back to the full commit.
#[rstest]
#[case::reviewed(
    "",
    EvolutionPlace::Version { number: 1, recorded: 3, reviewed: true },
    EvolutionPlace::Version { number: 2, recorded: 3, reviewed: false },
)]
#[case::never_reviewed(
    "kk",
    EvolutionPlace::Version { number: 1, recorded: 2, reviewed: false },
    EvolutionPlace::Version { number: 2, recorded: 2, reviewed: false },
)]
#[tokio::test(flavor = "multi_thread")]
async fn braces_go_to_the_reviewed_version_and_back_to_the_full_commit(
    #[case] keys: &str,
    #[case] base: EvolutionPlace,
    #[case] newer: EvolutionPlace,
) {
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let (_repo, mut app) = rewritten_after_the_review_of_two_commits(state_dir.path()).await;
    app.keys([keys, "{"]).await;

    assert_eq!(app.selection().version, Some(base));
    app.keys(["]"]).await;
    assert_eq!(app.selection().version, Some(newer));

    app.keys(["}"]).await;
    assert_eq!(app.selection().version, None);
    app.keys(["}"]).await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unavailable(
            pressed,
            Unavailability::Only(Place::Version)
        ))) if *pressed == Key::char('}')
    );
}

/// The change since the review and the reviewed version are the same kind of version in every commit, so they stay
/// when the selection moves to another commit. A numbered version belongs to its commit, so the next one shows in full.
#[rstest]
#[case::since_review("[", [Some(EvolutionPlace::SinceReview), None])]
#[case::reviewed_version(
    "{",
    [
        Some(EvolutionPlace::Version { number: 1, recorded: 2, reviewed: true }),
        Some(EvolutionPlace::Version { number: 1, recorded: 2, reviewed: false }),
    ]
)]
#[case::numbered_version("[[", [None, None])]
#[tokio::test(flavor = "multi_thread")]
async fn a_version_stays_the_same_kind_of_version_on_another_commit(
    #[case] keys: &str,
    #[case] places: [Option<EvolutionPlace>; 2],
) {
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let (_repo, mut app) = rewritten_after_the_review_of_two_commits(state_dir.path()).await;
    app.keys([keys]).await;

    let mut shown = Vec::new();
    for _ in 0..2 {
        app.keys(["k"]).await;
        shown.push(app.selection().version);
    }

    assert_eq!(shown, places);
}

/// The files pane keeps its selected file in the version, by its path.
#[tokio::test(flavor = "multi_thread")]
async fn a_version_keeps_the_file_that_the_files_pane_selects() {
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let (_repo, mut app) = rewritten_after_the_review_of_two_commits(state_dir.path()).await;
    app.keys([
        // Enter the files pane and move to its last file (`z.rs`).
        "l", "ze", "<esc>",
    ])
    .await;
    assert_eq!(
        app.selection().head.after_commit(),
        [PathStep::File(RepoPath::new("z.rs"))]
    );

    app.keys(["["]).await;

    assert_eq!(app.selection().version, Some(EvolutionPlace::SinceReview));
    assert_eq!(
        app.selection().head.after_commit(),
        [PathStep::File(RepoPath::new("z.rs"))]
    );
}

/// A list's items decide what the panes show, so the unreviewed list shows its item in the full commit, also when it
/// opens while the panes show a version, and the keys that show a version work only in the panes.
#[tokio::test(flavor = "multi_thread")]
async fn a_list_shows_its_item_in_the_full_commit_and_the_version_keys_work_only_in_the_panes() {
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let (_repo, mut app) = rewritten_after_the_review_of_two_commits(state_dir.path()).await;
    app.keys(["["]).await;
    assert_eq!(app.selection().version, Some(EvolutionPlace::SinceReview));

    app.keys(["sr"]).await;
    assert_eq!(app.selection().version, None);
    assert_eq!(
        app.selection().head.after_commit(),
        [
            PathStep::File(RepoPath::new("a.rs")),
            PathStep::Hunk { index: 0, count: 1 },
        ]
    );

    app.keys(["["]).await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unavailable(
            pressed,
            Unavailability::Only(Place::Panes)
        ))) if *pressed == Key::char('[')
    );
    assert_eq!(app.selection().version, None);
}

/// A version that `[` awaits shows only while the panes show the commit outside lists, so a list that opens before the
/// evolution arrives keeps showing its item in the full commit.
#[tokio::test(flavor = "multi_thread")]
async fn a_version_awaited_before_a_list_opens_doesn_t_show_in_the_list() {
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let (_repo, mut app) = rewritten_after_the_review_of_two_commits(state_dir.path()).await;

    // Leave the commit and come back, so that the app drops its evolution, then press `[` and open the unreviewed list
    // before a worker lists the evolution.
    for code in ['k', 'j', '[', 's', 'r'] {
        app.key_ahead(KeyCode::Char(code));
    }
    app.settle().await;

    assert_eq!(app.selection().focused, Focused::Pane(Pane::List));
    assert_eq!(app.selection().version, None);
}
