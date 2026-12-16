//! Benchmarks of what a key press costs in a large diff: drawing a frame, with the semantic mode's highlights, with the
//! word mode's and without syntax highlighting, moving the selection and drawing, and scrolling until the new rows are
//! highlighted.
//!
//! Together with `large_commits` and `stack`, this guards the constant-time UI budget described in [`jujuba_core`]. Run in
//! release mode to measure changes that could cost time.
//!
//! The working-copy commit changes every tenth line of a Rust file of 20,000 lines and 840 KB, which makes 2,000 hunks
//! and about 16,000 rows in the diff pane.

use divan::Bencher;
use jujuba_core::{Options, SizeLimits};
use jujuba_repo_fixture::TestRepo;
use tempfile::TempDir;

use crate::harness::BenchApp;

mod harness;

#[global_allocator]
static ALLOC: divan::AllocProfiler = divan::AllocProfiler::system();

fn main() {
    divan::main();
}

/// A frame of the file, with its syntax and the semantic mode's highlights.
#[divan::bench]
fn draw(bencher: Bencher) {
    let (_repo, _state_dir, _runtime, mut harness) = launch();

    bencher.bench_local(|| harness.draw());
}

/// A frame of the file in the word mode, to compare with [`draw`].
#[divan::bench]
fn draw_in_the_word_mode(bencher: Bencher) {
    let (_repo, _state_dir, runtime, mut harness) = launch();
    runtime.block_on(harness.keys([" ", "d"]));
    let screen = harness.screen();
    assert!(screen.contains("Diff mode: word"), "{screen}");

    bencher.bench_local(|| harness.draw());
}

/// A frame of the file without syntax highlighting, to compare with [`draw`].
#[divan::bench]
fn draw_without_syntax(bencher: Bencher) {
    let (_repo, _state_dir, _runtime, mut harness) = launch_with(SizeLimits {
        syntax: 0,
        ..SizeLimits::default()
    });

    bencher.bench_local(|| harness.draw());
}

/// Scrolls half a page down in view mode, which scrolls rows into the neighbourhood of the view, waits until the
/// workers highlighted them, and draws.
#[divan::bench]
fn half_page_and_highlight(bencher: Bencher) {
    let (_repo, _state_dir, runtime, mut harness) = launch();
    runtime.block_on(harness.keys(["z"]));

    bencher.bench_local(|| {
        runtime.block_on(harness.keys(["d"]));
        harness.draw();
    });
}

/// Moves to the next line, which may scroll the pane, and draws.
#[divan::bench]
fn next_line_and_draw(bencher: Bencher) {
    let (_repo, _state_dir, runtime, mut harness) = launch();

    bencher.bench_local(|| {
        runtime.block_on(harness.keys(["j"]));
        harness.draw();
    });
}

/// Moves to the next hunk, which scrolls the pane, and draws.
#[divan::bench]
fn next_hunk_and_draw(bencher: Bencher) {
    let (_repo, _state_dir, runtime, mut harness) = launch();
    runtime.block_on(harness.keys(["h"]));

    bencher.bench_local(|| {
        runtime.block_on(harness.keys(["j"]));
        harness.draw();
    });
}

/// The repository, the state directory, and the app on it with a line of the file selected and its highlights drawn,
/// on the runtime that runs the app's work.
fn launch() -> (TestRepo, TempDir, tokio::runtime::Runtime, BenchApp) {
    launch_with(SizeLimits::default())
}

/// [`launch`], with the size limits `limits`.
fn launch_with(limits: SizeLimits) -> (TestRepo, TempDir, tokio::runtime::Runtime, BenchApp) {
    let line = |index: usize, changed: bool| {
        let marker = if changed { "changed" } else { "line" };

        format!("    let value_{index} = compute({marker}, {index});\n")
    };
    let old: String = (0..LINES).map(|index| line(index, false)).collect();
    let new: String = (0..LINES).map(|index| line(index, index % CHANGE_EVERY == 0)).collect();

    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[("large.rs", Some(&old))]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(&[&trunk], "change every tenth line", &[("large.rs", Some(&new))]);
    repo.edit(&commit);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("the runtime starts");
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let harness = runtime.block_on(async {
        let mut harness = BenchApp::launch_with(Options {
            limits,
            ..BenchApp::options(repo.root(), state_dir.path())
        })
        .await;
        // From the commit to its description, the file, its first hunk, and the hunk's first line.
        harness.keys(["l", "j", "ll"]).await;

        harness
    });

    (repo, state_dir, runtime, harness)
}

const LINES: usize = 20_000;
const CHANGE_EVERY: usize = 10;
