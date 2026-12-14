//! Benchmarks of the work on the UI thread that could grow with the size of a commit, a diff, the stack or the number
//! of comments: the full diffs that a commit of 2,000 files brings once it is next to the focus, the matches of a
//! search in a diff of 50,000 lines, frames, keys among 300 comments, a mark, and the diffs of a snapshot of 2,000
//! files.
//!
//! Together with `frame` and `stack`, this guards the constant-time UI budget described in [`jujuba`]. Run in release
//! mode to measure changes that could cost time.
//!
//! The stack has 300 commits that each change 10 of a pool of 2,000 files of 100 lines, then a commit that changes all
//! 2,000 files, a commit that changes every tenth line of a file of 50,000 lines, and the working-copy commit. The
//! stack pane lists them newest first: the working-copy commit, the large diff, the wide commit, and the 300 others.
//! The screen has 200 columns and 60 rows.

use std::cell::RefCell;

use crossterm::event::{Event as TerminalEvent, KeyCode, KeyEvent, KeyModifiers};
use divan::Bencher;
use itertools::Itertools as _;
use jujuba::Event;
use jujuba::TestApp;
use repo::{ChangedPaths, Config, Notification, Range, Stack, Workspace};
use repo_fixture::{Commit, TestRepo};

#[global_allocator]
static ALLOC: divan::AllocProfiler = divan::AllocProfiler::system();

fn main() {
    divan::main();
}

/// Moves the focus next to the wide commit, from the second commit below it to the first, which asks for the full
/// diffs of its 2,000 files. The cache has them, so they arrive at once, and the app handles them before the next
/// frame, as the binary does. Moving back, outside the measurement, drops them again.
#[divan::bench]
fn next_to_a_wide_commit(bencher: Bencher) {
    let (_repo, runtime, harness) = launch();
    let harness = RefCell::new(harness);
    // From the working-copy commit to the first commit below the wide one.
    runtime.block_on(harness.borrow_mut().keys(["jjj"]));
    // The app spawns the work of the requests on the runtime.
    let _context = runtime.enter();

    bencher
        .with_inputs(|| runtime.block_on(harness.borrow_mut().keys(["j"])))
        .bench_local_values(|()| {
            let mut harness = harness.borrow_mut();
            harness.handle(key(KeyCode::Char('k')));
            harness.handle_waiting();
        });
}

/// Types the second character of a search in the large diff, and handles the matches that the worker finds, which
/// replace those of the first character. Both queries match every row. The worker's search runs outside the
/// measurement.
#[divan::bench]
fn search_a_large_diff(bencher: Bencher) {
    let (_repo, runtime, harness) = launch();
    let harness = RefCell::new(harness);
    // From the working-copy commit to the first hunk of the large diff, and the search prompt.
    runtime.block_on(harness.borrow_mut().keys(["j", "l", "j", "l", "/"]));
    let _context = runtime.enter();

    bencher
        .with_inputs(|| {
            let mut harness = harness.borrow_mut();
            runtime.block_on(async {
                harness.key(KeyCode::Backspace).await;
                harness.key(KeyCode::Backspace).await;
                harness.keys(["v"]).await;
            });
            harness.handle(key(KeyCode::Char('a')));

            runtime.block_on(harness.next_result())
        })
        .bench_local_values(|matches| harness.borrow_mut().handle(matches));
}

/// A frame of the stack pane, the files pane with the 2,000 files of the wide commit, and the diff pane, with the focus
/// on a file in the middle of the files pane.
#[divan::bench]
fn draw_a_wide_commit(bencher: Bencher) {
    let (_repo, runtime, mut harness) = launch();
    // From the working-copy commit to the wide commit, and its 1,000th file.
    runtime.block_on(harness.keys(["jjl", &"j".repeat(FILES / 2)]));

    bencher.bench_local(|| harness.draw());
}

/// A frame of the large diff, whose hunks have 300 comments.
#[divan::bench]
fn draw_among_comments(bencher: Bencher) {
    let (_repo, _runtime, mut harness) = launch_with_comments();

    bencher.bench_local(|| harness.draw());
}

/// Moves to the next hunk of the large diff, whose hunks have 300 comments, and draws.
#[divan::bench]
fn next_hunk_among_comments(bencher: Bencher) {
    let (_repo, runtime, mut harness) = launch_with_comments();

    bencher.bench_local(|| {
        runtime.block_on(harness.keys(["j"]));
    });
}

/// Saves a comment on a hunk of the large diff, whose hunks have 300 comments, which lays out the diff's commit again,
/// and draws. Opening the editor and typing run outside the measurement.
#[divan::bench]
fn save_a_comment_among_comments(bencher: Bencher) {
    let (_repo, runtime, harness) = launch_with_comments();
    let harness = RefCell::new(harness);
    let _context = runtime.enter();

    bencher
        .with_inputs(|| {
            let mut harness = harness.borrow_mut();
            runtime.block_on(harness.keys(["ce", " Again."]));
        })
        .bench_local_values(|()| harness.borrow_mut().handle(key(KeyCode::Enter)));
}

/// Marks a hunk of the large diff reviewed with `r`, which moves to the next hunk, and draws. Undoing the mark runs
/// outside the measurement.
#[divan::bench]
fn mark_a_hunk(bencher: Bencher) {
    let (_repo, runtime, harness) = launch();
    let harness = RefCell::new(harness);
    // From the working-copy commit to the first hunk of the large diff.
    runtime.block_on(harness.borrow_mut().keys(["j", "l", "j", "l"]));
    let _context = runtime.enter();

    bencher
        .with_inputs(|| runtime.block_on(harness.borrow_mut().keys(["u"])))
        .bench_local_values(|()| harness.borrow_mut().handle(key(KeyCode::Char('r'))));
}

/// Handles the diffs of the 2,000 files that changed in a snapshot of the working copy, as one burst, and draws. The
/// snapshots alternate between two versions of the files, so the cache has their diffs. The new stack, the frame
/// after it, and the other results run outside the measurement.
#[divan::bench]
fn diffs_after_a_wide_snapshot(bencher: Bencher) {
    let (_repo, runtime, harness, stacks) = launch_with_wide_snapshots();
    let harness = RefCell::new(harness);
    let _context = runtime.enter();
    // The app starts on the second stack, so the first new one is the first.
    let mut next = 1;

    bencher
        .with_inputs(|| {
            next = 1 - next;
            let mut harness = harness.borrow_mut();
            harness.handle(Event::StackLoaded(Box::new(Ok(stacks[next].clone()))));

            let mut diffs = Vec::new();
            while diffs.len() < FILES {
                match runtime.block_on(harness.next_result()) {
                    Event::Diffed(more) => diffs.extend(more),
                    other => harness.handle(other),
                }
            }

            Event::Diffed(diffs)
        })
        .bench_local_values(|diffs| harness.borrow_mut().handle(diffs));
}

/// Handles a new stack after a snapshot of the working copy whose 2,000 files changed, and draws.
#[divan::bench]
fn reload_after_a_wide_snapshot(bencher: Bencher) {
    let (_repo, runtime, mut harness, stacks) = launch_with_wide_snapshots();
    let _context = runtime.enter();
    // The app starts on the second stack, so the first new one is the first.
    let mut next = 1;

    bencher.bench_local(|| {
        next = 1 - next;
        harness.handle(Event::StackLoaded(Box::new(Ok(stacks[next].clone()))));
    });
}

/// A copy of the repository, and the app on it with its diffs ready, on the runtime that runs the app's work.
fn launch() -> (TestRepo, tokio::runtime::Runtime, TestApp) {
    let repo = TestRepo::build_once(build);
    let runtime = runtime();
    let harness = runtime.block_on(launch_on(&repo));

    (repo, runtime, harness)
}

/// [`launch`], with a comment on each of the first [`COMMENTS`] hunks of the large diff, and the last of them selected.
fn launch_with_comments() -> (TestRepo, tokio::runtime::Runtime, TestApp) {
    let (repo, runtime, mut harness) = launch();
    runtime.block_on(async {
        // From the working-copy commit to the first hunk of the large diff.
        harness.keys(["j", "l", "j", "l"]).await;

        for comment in 0..COMMENTS {
            if comment > 0 {
                harness.keys(["j"]).await;
            }

            harness.keys(["cc", &format!("Comment {comment}."), "<enter>"]).await;
        }
    });

    (repo, runtime, harness)
}

/// A copy of the repository, and the app on it with its diffs ready, on the runtime that runs the app's work, with two
/// stacks of the repository in which the working copy changes all of the 2,000 files, each in another version.
fn launch_with_wide_snapshots() -> (TestRepo, tokio::runtime::Runtime, TestApp, [Stack; 2]) {
    let repo = TestRepo::build_once(build);
    let runtime = runtime();
    let stacks = runtime.block_on(async {
        let config = Config::from_environment().with_user_config([]);
        let workspace = Workspace::open(repo.root(), config).await.expect("the workspace opens");
        let mut live = workspace.open_live(Range::default()).await.expect("the stack loads");
        let mut stacks = Vec::new();
        for version in [COMMITS + 2, COMMITS + 3] {
            for file in 0..FILES {
                repo.write(&path(file), &text(file, version));
            }

            let snapshot = Notification {
                repository_changed: false,
                paths: ChangedPaths::Unknown,
            };
            let stack = live.apply(snapshot).await.expect("the snapshot succeeds");
            stacks.push(stack.expect("the snapshot finds the new files"));
        }

        stacks
    });
    let stacks = <[Stack; 2]>::try_from(stacks).expect("the loop takes two snapshots");
    let harness = runtime.block_on(launch_on(&repo));

    (repo, runtime, harness, stacks)
}

/// The app on `repo`, with its diffs ready, on a screen of 200 columns and 60 rows.
async fn launch_on(repo: &TestRepo) -> TestApp {
    let mut harness = TestApp::launch(repo.root()).await;
    harness.resize(200, 60);
    harness.settle().await;

    harness
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("the runtime starts")
}

/// Builds the repository of the stack.
fn build() -> TestRepo {
    let mut repo = TestRepo::init();
    let paths = (0..FILES).map(path).collect_vec();
    let large = |changed: bool| -> String {
        (0..LARGE_LINES)
            .map(|index| {
                let marker = if changed && index % 10 == 0 { "changed" } else { "line" };

                format!("    let value_{index} = compute({marker}, {index});\n")
            })
            .collect()
    };
    let mut commit = |parents: &[&Commit], description: &str, contents: &[(&str, String)]| {
        let changes = contents
            .iter()
            .map(|(path, content)| (*path, Some(content.as_str())))
            .collect_vec();

        repo.commit(parents, description, &changes)
    };
    let all = |version| {
        (0..FILES)
            .map(|file| (paths[file].as_str(), text(file, version)))
            .collect_vec()
    };

    let mut trunk_contents = all(0);
    trunk_contents.push(("large.rs", large(false)));
    let trunk = commit(&[], "trunk", &trunk_contents);
    let mut parent = trunk.clone();
    for version in 1..=COMMITS {
        let contents = (0..FILES_PER_COMMIT)
            .map(|index| {
                let file = (version * 7 + index) % FILES;

                (paths[file].as_str(), text(file, version))
            })
            .collect_vec();
        parent = commit(&[&parent], &format!("commit {version}"), &contents);
    }

    parent = commit(&[&parent], "change every file", &all(COMMITS + 1));
    parent = commit(&[&parent], "change every tenth line", &[("large.rs", large(true))]);
    let working_copy = commit(&[&parent], "the agent's work", &[]);
    repo.set_trunk(&trunk);
    repo.edit(&working_copy);

    repo
}

/// The path of the file at `file`.
fn path(file: usize) -> String {
    format!("src/module_{:02}/file_{file:04}.rs", file % 40)
}

/// The version `version` of the file at `file`: every line names the file, and every 40th line the version.
fn text(file: usize, version: usize) -> String {
    (0..LINES)
        .map(|index| {
            if index % 40 == 20 {
                format!("    let value_{index} = compute(v{version}, f{file}, {index});\n")
            } else {
                format!("    let value_{index} = compute(line, f{file}, {index});\n")
            }
        })
        .collect()
}

fn key(code: KeyCode) -> Event {
    Event::Terminal(TerminalEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)))
}

const COMMITS: usize = 300;
const COMMENTS: usize = 300;
const FILES_PER_COMMIT: usize = 10;
const FILES: usize = 2000;
const LINES: usize = 100;
const LARGE_LINES: usize = 50_000;
