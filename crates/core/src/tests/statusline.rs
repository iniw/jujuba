use std::assert_matches;

use jujuba_keymap::{Key, ListKind};
use jujuba_model::{LineNumber, RepoPath, Side};
use jujuba_outline::LineKey;
use jujuba_repo_fixture::TestRepo;
use tempfile::TempDir;

use super::{TestApp, support::*};
use crate::{
    Event, Options, SizeLimits,
    app::{
        CommitsScope, CrossEntryLevel, DiffScope, EntriesScope, EntryCounts, EntryScope, EvolutionPlace, Focused,
        HunkRange, Info, LineRange, Notice, OpenInEditorError, Pane, TokenRange, Warning, availability::Unavailability,
    },
};

/// The statusline says why a blocked key doesn't apply, silently ignores boundary no-ops, and tells the user when a key
/// isn't mapped (with a pointer to `?` unless a panel already lists its keys).
#[tokio::test(flavor = "multi_thread")]
async fn a_key_that_doesnt_apply_says_why() {
    let repo = added_then_removed();
    let mut app = TestApp::launch(repo.root()).await;

    // Boundary no-ops (`backspace`, `enter` outside a folder, `esc` in normal mode) produce no warning.
    for key in ["<bs>", "<enter>", "<esc>"] {
        app.keys([key]).await;
        assert!(app.notice().is_none(), "`{key}` at boundary warned: {:?}", app.notice());
    }

    // `o` on a commit explains that a file must be selected.
    app.keys(["o"]).await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::CantOpen(OpenInEditorError::NoFile)))
    );

    // Both commits, then the first hunk of their file `f`.
    app.keys(["zg<esc>vj<esc>ll"]).await;
    assert_eq!(
        app.selection_scope().diff,
        Some(DiffScope::Single {
            entry: EntryScope::File(RepoPath::new("f")),
            hunks: Some(HunkRange {
                first: 0,
                last: 0,
                count: 2,
            }),
            lines: None,
            tokens: None,
        })
    );

    // `[` in a multi-commit range explains that versions need one commit.
    app.keys(["["]).await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unavailable(
            Unavailability::VersionsNeedOneCommit
        )))
    );

    // Unmapped keys warn with a pointer to `?`.
    app.keys(["x"]).await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unmapped(pressed))) if *pressed == Key::char('x')
    );
    // The panel of a menu or of view mode lists its keys, which don't include `?`.
    for keys in ["s?", "z?"] {
        app.keys([keys]).await;
        assert_matches!(
            app.notice(),
            Some(Notice::Warning(Warning::UnmappedInPanel(pressed))) if *pressed == Key::char('?')
        );
    }

    // Pane-only movement keys (`h`, `l`, `H`, `L`) in a list tell the user to press `enter`.
    app.keys(["<esc>/l1<enter>l"]).await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unavailable(Unavailability::InList)))
    );
    assert_eq!(app.focused(), Focused::Pane(Pane::List));
    assert_eq!(app.list().kind, ListKind::Search);

    // `/` inside the search list opens a fresh search prompt in the same scope.
    app.keys(["/l2<enter>"]).await;
    assert_eq!(app.focused(), Focused::Pane(Pane::List));
    assert_eq!(app.list().kind, ListKind::Search);
    assert!(!app.list().items.is_empty());
}

/// A notice shows until a notice of its level or a higher one replaces it: a warning replaces an info, and an info
/// doesn't replace a warning.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_doesnt_replace_a_notice_of_a_higher_level() {
    let repo = two_files();
    let mut app = TestApp::launch(repo.root()).await;

    app.keys(["ze<esc>j"]).await;
    assert_matches!(app.notice(), Some(Notice::Info(Info::Wrapped("stack"))));
    app.keys(["x"]).await;
    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unmapped(pressed))) if *pressed == Key::char('x')
    );

    app.keys(["j"]).await;

    assert_matches!(
        app.notice(),
        Some(Notice::Warning(Warning::Unmapped(pressed))) if *pressed == Key::char('x')
    );
}

/// Multi-commit ranges always project `oldest..newest (count)` regardless of extension direction, and evolution
/// versions appear alongside the commit and its files.
#[tokio::test(flavor = "multi_thread")]
async fn multi_commit_and_version_scopes_track_full_ranges() {
    let (repo, [oldest, _, newest]) = three_commits();
    let oldest_id = repo.find("oldest").change_id();
    let newest_id = repo.find("newest").change_id();
    let mut app = TestApp::launch(repo.root()).await;

    // Extending upward from oldest to newest and downward from newest to oldest produce the same canonical range.
    app.keys(["vkk"]).await;
    assert_matches!(
        &app.selection_scope().commits,
        Some(CommitsScope::Range {
            oldest,
            newest,
            count: 3,
        }) if oldest.id == oldest_id && newest.id == newest_id
    );
    let expected_commits = format!("{oldest}..{newest} (3)");
    assert!(
        app.statusline().starts_with(&format!("{expected_commits} ")),
        "{}",
        app.statusline()
    );

    app.keys(["<esc>zg<esc>vjj"]).await;
    assert_matches!(
        &app.selection_scope().commits,
        Some(CommitsScope::Range {
            oldest,
            newest,
            count: 3,
        }) if oldest.id == oldest_id && newest.id == newest_id
    );

    // Step into the combined files (`m`, `n`, `o`) and extend across the first two files.
    app.keys(["<esc>lvj"]).await;
    assert_eq!(
        app.selection_scope().files,
        Some(EntriesScope::Multiple(EntryCounts {
            has_description: false,
            files: 2,
        }))
    );

    // Stepping into Diff keeps the enclosing `2 files` scope alongside the focused file and hunk.
    app.keys(["<esc>l"]).await;
    assert_eq!(
        app.selection_scope().files,
        Some(EntriesScope::Multiple(EntryCounts {
            has_description: false,
            files: 2,
        }))
    );
    assert_eq!(
        app.selection_scope().diff,
        Some(DiffScope::Single {
            entry: EntryScope::File(RepoPath::new("m")),
            hunks: Some(HunkRange {
                first: 0,
                last: 0,
                count: 1,
            }),
            lines: None,
            tokens: None,
        })
    );

    // Extending across both files of the 2-file scope projects a matching cross-entry hunk selection.
    app.keys(["vj"]).await;
    assert_eq!(
        app.selection_scope().diff,
        Some(DiffScope::CrossEntry {
            entries: EntryCounts {
                has_description: false,
                files: 2,
            },
            level: CrossEntryLevel::Hunk,
            count: 2,
        })
    );

    // Viewing an evolution version projects the listed version alongside commits and files.
    let repo = rewritten_commit();
    let mut app = TestApp::launch(repo.root()).await;

    app.keys(["["]).await;
    assert_eq!(
        app.selection_scope().version,
        Some(EvolutionPlace::Version {
            number: 2,
            recorded: 2,
            reviewed: false,
        })
    );

    app.keys(["lj"]).await;
    assert_eq!(
        app.selection_scope().version,
        Some(EvolutionPlace::Version {
            number: 2,
            recorded: 2,
            reviewed: false,
        })
    );
    assert_eq!(
        app.selection_scope().files,
        Some(EntriesScope::File(RepoPath::new("b")))
    );
}

/// `App::selection_scope` tracks folder scopes, multi-hunk/line/token ranges, cross-side line ranges, description line
/// ranges, and `CommentEditor::place` uses the same `..` line range format.
#[tokio::test(flavor = "multi_thread")]
async fn folder_hunk_line_and_token_ranges_project_the_nested_scope_chain() {
    let repo = round_trips();
    let mut app = TestApp::launch(repo.root()).await;

    // Selecting description + folder `src/` (2 files).
    app.keys(["lvj"]).await;
    assert_eq!(
        app.selection_scope().files,
        Some(EntriesScope::Multiple(EntryCounts {
            has_description: true,
            files: 2,
        }))
    );

    // Selecting folder `src/` alone and entering Diff keeps the folder scope alongside `src/a.rs`.
    app.keys(["<esc>kj", "l"]).await;
    assert_eq!(
        app.selection_scope().files,
        Some(EntriesScope::Folder(RepoPath::new("src")))
    );
    assert_eq!(
        app.selection_scope().diff,
        Some(DiffScope::Single {
            entry: EntryScope::File(RepoPath::new("src/a.rs")),
            hunks: Some(HunkRange {
                first: 0,
                last: 0,
                count: 2,
            }),
            lines: None,
            tokens: None,
        })
    );

    // Extending across both hunks of `a.rs`, then into `b.rs`.
    app.keys(["vj"]).await;
    assert_eq!(
        app.selection_scope().diff,
        Some(DiffScope::Single {
            entry: EntryScope::File(RepoPath::new("src/a.rs")),
            hunks: Some(HunkRange {
                first: 0,
                last: 1,
                count: 2,
            }),
            lines: None,
            tokens: None,
        })
    );

    app.keys(["j"]).await;
    assert_eq!(
        app.selection_scope().diff,
        Some(DiffScope::CrossEntry {
            entries: EntryCounts {
                has_description: false,
                files: 2,
            },
            level: CrossEntryLevel::Hunk,
            count: 3,
        })
    );

    // Collapse to `a.rs` hunk 1 and enter lines: line 1 (context), line -2 (removed), line 2 (added), line 3 (context).
    app.keys(["<esc>kk"]).await;
    app.keys(["lj"]).await;
    assert_eq!(
        app.selection_scope().diff,
        Some(DiffScope::Single {
            entry: EntryScope::File(RepoPath::new("src/a.rs")),
            hunks: Some(HunkRange {
                first: 0,
                last: 0,
                count: 2,
            }),
            lines: Some(LineRange {
                first: LineKey {
                    side: Side::Old,
                    number: LineNumber::new(2),
                },
                last: LineKey {
                    side: Side::Old,
                    number: LineNumber::new(2),
                },
            }),
            tokens: None,
        })
    );

    // Comment editor header on removed line `-2`.
    app.keys(["cc"]).await;
    assert_eq!(app.comment_editor().expect("editor open").place, "src/a.rs:-2");
    app.keys(["<esc>"]).await;

    // Cross-side range `-2..2` (removed line 2 to added line 2).
    app.keys(["vj"]).await;
    assert_eq!(
        app.selection_scope().diff,
        Some(DiffScope::Single {
            entry: EntryScope::File(RepoPath::new("src/a.rs")),
            hunks: Some(HunkRange {
                first: 0,
                last: 0,
                count: 2,
            }),
            lines: Some(LineRange {
                first: LineKey {
                    side: Side::Old,
                    number: LineNumber::new(2),
                },
                last: LineKey {
                    side: Side::New,
                    number: LineNumber::new(2),
                },
            }),
            tokens: None,
        })
    );

    // Multi-line new-side range `2..3` (extending upward from 3 to 2 keeps canonical order).
    app.keys(["<esc>jvk"]).await;
    assert_eq!(
        app.selection_scope().diff,
        Some(DiffScope::Single {
            entry: EntryScope::File(RepoPath::new("src/a.rs")),
            hunks: Some(HunkRange {
                first: 0,
                last: 0,
                count: 2,
            }),
            lines: Some(LineRange {
                first: LineKey {
                    side: Side::New,
                    number: LineNumber::new(2),
                },
                last: LineKey {
                    side: Side::New,
                    number: LineNumber::new(3),
                },
            }),
            tokens: None,
        })
    );
    app.keys(["cc"]).await;
    assert_eq!(app.comment_editor().expect("editor open").place, "src/a.rs:2..3");
    app.keys(["<esc>"]).await;

    // Lowering a two-line selection to tokens projects the token count across lines.
    app.keys(["l"]).await;
    assert_matches!(
        app.selection_scope().diff,
        Some(DiffScope::Single {
            tokens: Some(TokenRange::AcrossLines { count }),
            ..
        }) if count > 1
    );

    // Collapsing to line 2 (`let two = 2;`) and extending tokens on one line projects `WithinLine { 0..=2 }`.
    app.keys(["<esc>h<esc>kjl", "vjj"]).await;
    assert_eq!(
        app.selection_scope().diff,
        Some(DiffScope::Single {
            entry: EntryScope::File(RepoPath::new("src/a.rs")),
            hunks: Some(HunkRange {
                first: 0,
                last: 0,
                count: 2,
            }),
            lines: Some(LineRange {
                first: LineKey {
                    side: Side::New,
                    number: LineNumber::new(2),
                },
                last: LineKey {
                    side: Side::New,
                    number: LineNumber::new(2),
                },
            }),
            tokens: Some(TokenRange::WithinLine { first: 0, last: 2 }),
        })
    );

    // Description multi-line range projects `EntryScope::Description` with `lines 1..2`.
    app.keys(["<esc>hhhkllvj"]).await;
    assert_eq!(
        app.selection_scope().diff,
        Some(DiffScope::Single {
            entry: EntryScope::Description,
            hunks: Some(HunkRange {
                first: 0,
                last: 0,
                count: 1,
            }),
            lines: Some(LineRange {
                first: LineKey {
                    side: Side::New,
                    number: LineNumber::new(1),
                },
                last: LineKey {
                    side: Side::New,
                    number: LineNumber::new(2),
                },
            }),
            tokens: None,
        })
    );
}

/// Selecting a subset vs all files inside a multi-file Files scope projects the exact enclosing and spanned counts.
#[tokio::test(flavor = "multi_thread")]
async fn cross_file_subsets_project_enclosing_and_spanned_counts() {
    let repo = three_files();
    let mut app = TestApp::launch(repo.root()).await;

    // Select all 3 files (`a.rs`, `b.rs`, `c.rs`) and enter Diff on `a.rs`.
    app.keys(["ljvjj<esc>l"]).await;
    assert_eq!(
        app.selection_scope().files,
        Some(EntriesScope::Multiple(EntryCounts {
            has_description: false,
            files: 3,
        }))
    );
    assert_eq!(
        app.selection_scope().diff,
        Some(DiffScope::Single {
            entry: EntryScope::File(RepoPath::new("a.rs")),
            hunks: Some(HunkRange {
                first: 0,
                last: 0,
                count: 1,
            }),
            lines: None,
            tokens: None,
        })
    );

    // Extend to `b.rs` (2 of the 3 files).
    app.keys(["vj"]).await;
    assert_eq!(
        app.selection_scope().diff,
        Some(DiffScope::CrossEntry {
            entries: EntryCounts {
                has_description: false,
                files: 2,
            },
            level: CrossEntryLevel::Hunk,
            count: 2,
        })
    );

    // Extend to `c.rs` (all 3 files of the enclosing scope).
    app.keys(["j"]).await;
    assert_eq!(
        app.selection_scope().diff,
        Some(DiffScope::CrossEntry {
            entries: EntryCounts {
                has_description: false,
                files: 3,
            },
            level: CrossEntryLevel::Hunk,
            count: 3,
        })
    );
}

/// Pending (hunkless) files in Diff project `hunks: None` alone, update accurately when their diffs arrive under a
/// cross-entry hunk selection (whether at an endpoint or in the middle), and count all covered hunks when lowered via
/// `l`.
#[tokio::test(flavor = "multi_thread")]
async fn pending_hunkless_file_and_mixed_selections_report_exact_scopes() {
    let repo = two_hunks();
    let mut app = TestApp::launch(repo.root()).await;

    // Add `a_pending.rs` (sorts before `f`, will have 2 hunks once diffed) and hold `Event::Diffed`.
    let pending_two_hunks = (1..=25).map(|line| format!("line {line}\n")).collect::<String>();
    repo.write("a_pending.rs", &pending_two_hunks);
    let is_diffed = |event: &Event| matches!(event, Event::Diffed(_));
    let held = app.hold_events(is_diffed, is_diffed).await;

    // Focusing `a_pending.rs` alone in Diff projects `hunks: None`.
    app.keys_ahead("ljl");
    assert_eq!(
        app.selection_scope().diff,
        Some(DiffScope::Single {
            entry: EntryScope::File(RepoPath::new("a_pending.rs")),
            hunks: None,
            lines: None,
            tokens: None,
        })
    );

    // Span `a_pending.rs` (pending) + `f` hunk 1 (`2 hunks`), then lower via `l` covering all 3 hunk-level items.
    app.keys_ahead("hvjl");
    app.keys_ahead("vj");
    assert_eq!(
        app.selection_scope().diff,
        Some(DiffScope::CrossEntry {
            entries: EntryCounts {
                has_description: false,
                files: 2,
            },
            level: CrossEntryLevel::Hunk,
            count: 2,
        })
    );

    app.keys_ahead("l");
    assert_eq!(
        app.selection_scope().diff,
        Some(DiffScope::CrossEntry {
            entries: EntryCounts {
                has_description: false,
                files: 2,
            },
            level: CrossEntryLevel::Hunk,
            count: 3,
        })
    );

    for event in held {
        app.handle(event);
    }
    app.settle().await;

    // When a pending file at an endpoint or in the middle receives its diff while spanned at `Level::Hunk`, carrying
    // the selection keeps `count` equal to the true number of hunks.
    let mut repo = TestRepo::init();
    let trunk = repo.commit(
        &[],
        "trunk",
        &[
            ("a.rs", Some("old a\n")),
            ("c.rs", Some("old c\n")),
            ("b_pending.rs", Some(&lines(&[]))),
        ],
    );
    repo.set_trunk(&trunk);
    let commit = repo.commit(
        &[&trunk],
        "base",
        &[("a.rs", Some("new a\n")), ("c.rs", Some("new c\n"))],
    );
    repo.edit(&commit);
    let mut app = TestApp::launch(repo.root()).await;

    // Modify `b_pending.rs` with 2 hunks (sorts between `a.rs` and `c.rs`) while holding its `Event::Diffed`.
    repo.write("b_pending.rs", &lines(&[(2, "two"), (18, "eighteen")]));
    let held = app.hold_events(is_diffed, is_diffed).await;

    // Middle pending file: select `a.rs`, `b_pending.rs`, `c.rs` in Files, enter Diff, span all 3 (`3 hunks`).
    app.keys_ahead("ljvjj<esc>l");
    app.keys_ahead("vjj");
    assert_eq!(
        app.selection_scope().diff,
        Some(DiffScope::CrossEntry {
            entries: EntryCounts {
                has_description: false,
                files: 3,
            },
            level: CrossEntryLevel::Hunk,
            count: 3,
        })
    );

    // Releasing the diff gives `b_pending.rs` 2 hunks; total hunks across `a.rs` (1) + `b_pending.rs` (2) + `c.rs` (1)
    // must be 4 (not 5 from a stale `Entry` span).
    for event in held {
        app.handle(event);
    }
    app.settle().await;
    assert_eq!(
        app.selection_scope().diff,
        Some(DiffScope::CrossEntry {
            entries: EntryCounts {
                has_description: false,
                files: 3,
            },
            level: CrossEntryLevel::Hunk,
            count: 4,
        })
    );

    // Endpoint pending file: add `0_pending.rs` with 2 hunks (modifying a trunk file) before `a.rs`.
    let mut repo = TestRepo::init();
    let trunk = repo.commit(
        &[],
        "trunk",
        &[("0_pending.rs", Some(&lines(&[]))), ("a.rs", Some("old a\n"))],
    );
    repo.set_trunk(&trunk);
    let commit = repo.commit(&[&trunk], "base", &[("a.rs", Some("new a\n"))]);
    repo.edit(&commit);
    let mut app = TestApp::launch(repo.root()).await;

    repo.write("0_pending.rs", &lines(&[(2, "two"), (18, "eighteen")]));
    let held = app.hold_events(is_diffed, is_diffed).await;

    app.keys_ahead("ljvj<esc>l");
    app.keys_ahead("vj");
    assert_eq!(
        app.selection_scope().diff,
        Some(DiffScope::CrossEntry {
            entries: EntryCounts {
                has_description: false,
                files: 2,
            },
            level: CrossEntryLevel::Hunk,
            count: 2,
        })
    );

    for event in held {
        app.handle(event);
    }
    app.settle().await;
    assert_eq!(
        app.selection_scope().diff,
        Some(DiffScope::CrossEntry {
            entries: EntryCounts {
                has_description: false,
                files: 2,
            },
            level: CrossEntryLevel::Hunk,
            count: 3,
        })
    );
}

/// Selecting two pending files in `Diff` keeps `Level::Hunk`, expands both files' hunks as their diffs arrive
/// staggered, and advances the trailing endpoint to the last hunk so descending with `l` does not drop trailing hunks.
#[tokio::test(flavor = "multi_thread")]
async fn two_pending_files_keep_all_hunks_when_diffs_arrive() {
    let lines = |changed: &[(usize, &str)]| {
        (1..=20)
            .map(|n| {
                changed
                    .iter()
                    .find(|&&(line, _)| line == n)
                    .map_or_else(|| format!("line {n}\n"), |(_, text)| format!("{text}\n"))
            })
            .collect::<String>()
    };
    let mut repo = TestRepo::init();
    let trunk = repo.commit(
        &[],
        "trunk",
        &[("a.rs", Some(&lines(&[]))), ("b.rs", Some(&lines(&[])))],
    );
    repo.set_trunk(&trunk);
    let commit = repo.commit(
        &[&trunk],
        "both",
        &[
            ("a.rs", Some(&lines(&[(2, "a two"), (18, "a eighteen")]))),
            ("b.rs", Some(&lines(&[(2, "b two"), (18, "b eighteen")]))),
        ],
    );
    repo.edit(&commit);
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::start(TestApp::options(repo.root(), state_dir.path()));

    let (mut stack, mut review, mut diffed) = (false, false, 0usize);
    let held = app
        .hold_events(
            |event| matches!(event, Event::Diffed(_)),
            |event| {
                match event {
                    Event::StackLoaded(_) => stack = true,
                    Event::ReviewLoaded(_) => review = true,
                    Event::Diffed(_) => diffed += 1,
                    _ => {}
                }
                stack && review && diffed == 2
            },
        )
        .await;

    // Select both pending files in Files (`a.rs` and `b.rs`), enter Diff, and extend across both pending files.
    app.keys_ahead("ljvj<esc>l");
    app.keys_ahead("vj");
    assert_eq!(
        app.selection_scope().diff,
        Some(DiffScope::CrossEntry {
            entries: EntryCounts {
                has_description: false,
                files: 2,
            },
            level: CrossEntryLevel::Hunk,
            count: 2,
        })
    );

    // Deliver the two diffs one at a time (staggered): 2 -> 3 -> 4 hunks, never downgrading to `Level::Entry`.
    let mut held = held.into_iter();
    app.handle(held.next().expect("first diff held"));
    assert_eq!(
        app.selection_scope().diff,
        Some(DiffScope::CrossEntry {
            entries: EntryCounts {
                has_description: false,
                files: 2,
            },
            level: CrossEntryLevel::Hunk,
            count: 3,
        })
    );
    app.handle(held.next().expect("second diff held"));
    app.settle().await;
    assert_eq!(
        app.selection_scope().diff,
        Some(DiffScope::CrossEntry {
            entries: EntryCounts {
                has_description: false,
                files: 2,
            },
            level: CrossEntryLevel::Hunk,
            count: 4,
        })
    );

    // Lowering to lines must keep all 4 hunks covered (the trailing endpoint moved to `b.rs`'s second hunk).
    app.keys(["l"]).await;
    assert_matches!(
        app.selection_scope().diff,
        Some(DiffScope::CrossEntry {
            entries: EntryCounts {
                has_description: false,
                files: 2,
            },
            level: CrossEntryLevel::Line,
            count,
        }) if count > 10
    );
    // Lifting back to hunks still covers all 4 hunks.
    app.keys(["h"]).await;
    assert_eq!(
        app.selection_scope().diff,
        Some(DiffScope::CrossEntry {
            entries: EntryCounts {
                has_description: false,
                files: 2,
            },
            level: CrossEntryLevel::Hunk,
            count: 4,
        })
    );
}

/// Carrying a token-level selection onto untokenized lines (for example lines over `tokenized_line`) does not fabricate
/// token indices from line indices or token counts from line counts.
#[tokio::test(flavor = "multi_thread")]
async fn token_selection_carried_onto_untokenized_lines_omits_token_step() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(&[&trunk], "", &[("a.rs", Some("x\ny\na b\n"))]);
    repo.edit(&commit);

    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let options = Options {
        limits: SizeLimits {
            tokenized_line: 10,
            ..SizeLimits::default()
        },
        ..TestApp::options(repo.root(), state_dir.path())
    };
    let mut app = TestApp::launch_with(options).await;

    // Select token 2 (`b`) on line 3.
    app.keys(["ljlljjlj"]).await;
    assert_matches!(
        app.selection_scope().diff,
        Some(DiffScope::Single {
            tokens: Some(TokenRange::WithinLine { first: 1, last: 1 }),
            ..
        })
    );

    // Rewrite line 3 past `tokenized_line` so it has no tokens; `tokens` must become `None`, not line index `2`.
    repo.write("a.rs", "\n\n0123456789abcdef\n");
    app.wait_until_state(|state| {
        matches!(
            state.selection_scope().diff,
            Some(DiffScope::Single {
                lines: Some(_),
                tokens: None,
                ..
            })
        )
    })
    .await;

    // Now test a multi-line token selection rewritten past `tokenized_line`.
    repo.write("a.rs", "a b\nc d\n");
    app.wait_until_state(|state| {
        matches!(
            state.selection_scope().diff,
            Some(DiffScope::Single {
                tokens: Some(TokenRange::WithinLine { .. }),
                ..
            })
        )
    })
    .await;
    app.keys(["h<esc>kvjl"]).await;
    assert_matches!(
        app.selection_scope().diff,
        Some(DiffScope::Single {
            tokens: Some(TokenRange::AcrossLines { .. }),
            ..
        })
    );

    repo.write("a.rs", "0123456789abcdef\nfedcba9876543210\n");
    app.wait_until_state(|state| {
        matches!(
            state.selection_scope().diff,
            Some(DiffScope::Single {
                lines: Some(_),
                tokens: None,
                ..
            })
        )
    })
    .await;
}
