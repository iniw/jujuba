//! Benchmarks of what a large stack costs on the UI thread: a reload after the agent wrote a file, and a frame.
//!
//! Together with `frame` and `large_commits`, this guards the constant-time UI budget described in [`jujuba_core`]. Run in
//! release mode to measure changes that could cost time.
//!
//! The stack has 200 commits on `trunk()`, each of which changes 20 of a pool of 200 files of 400 lines, one line in
//! every 40. Each file of each commit has a diff of its own, so the stack has 4,000 diffs, 40,000 hunks and about
//! 320,000 rows.

use std::{path::PathBuf, sync::OnceLock};

use divan::Bencher;
use indoc::formatdoc;
use itertools::Itertools as _;
use jujuba_core::Event;
use jujuba_repo::{ChangedPaths, Config, Notification, Range, Stack, Workspace};
use jujuba_repo_fixture::TestRepo;

use crate::harness::BenchApp;

mod harness;

#[global_allocator]
static ALLOC: divan::AllocProfiler = divan::AllocProfiler::system();

fn main() {
    // The repository takes long to build, so the benchmarks share it, and it is deleted when they are done.
    let _repo = build();
    divan::main();
}

/// A reload after the agent wrote a file in the working copy: the app gets the new stack, and draws the next frame.
/// The stacks alternate, so that each reload changes the working-copy commit. The diff pane shows the files of the
/// commit below the working-copy commit, with their syntax and the semantic mode's highlights.
#[divan::bench]
fn reload_after_a_write(bencher: Bencher) {
    let (runtime, mut harness) = launch();
    // From the working-copy commit to the folder `src` of the commit below, which holds all its files.
    runtime.block_on(harness.keys(["j", "l", "j"]));
    // The app spawns the work of the new stack on the runtime.
    let _context = runtime.enter();
    let mut next = 0;

    bencher.bench_local(|| {
        next = 1 - next;
        harness.handle(Event::StackLoaded(Box::new(Ok(fixture().stacks[next].clone()))));
        harness.draw();
    });
}

/// A frame of the stack, with the newest commit selected.
#[divan::bench]
fn draw(bencher: Bencher) {
    let (_runtime, mut harness) = launch();

    bencher.bench_local(|| harness.draw());
}

/// Moves to the next commit and draws, which changes the commit that the diff pane and the files pane show.
#[divan::bench]
fn next_commit_and_draw(bencher: Bencher) {
    let (runtime, mut harness) = launch();

    bencher.bench_local(|| {
        runtime.block_on(harness.keys(["j"]));
        harness.draw();
    });
}

/// The root of the repository of the stack, and two stacks of it that differ in the file that the agent last wrote in
/// the working copy.
struct Fixture {
    root: PathBuf,
    stacks: [Stack; 2],
}

static FIXTURE: OnceLock<Fixture> = OnceLock::new();

/// Builds the repository of the stack, sets [`FIXTURE`] to its root and to two stacks of it, and returns it, which
/// deletes the repository when it is dropped.
fn build() -> TestRepo {
    let mut repo = TestRepo::init();
    let paths = (0..FILES)
        .map(|file| format!("src/module_{:02}/file_{file:04}.rs", file % 20))
        .collect_vec();
    let initial = (0..FILES).map(|file| text(file, 0)).collect_vec();
    let changes = paths
        .iter()
        .zip(&initial)
        .map(|(path, content)| (path.as_str(), Some(content.as_str())))
        .collect_vec();
    let trunk = repo.commit(&[], "trunk", &changes);
    repo.set_trunk(&trunk);

    let mut parent = trunk;
    for commit in 1..=COMMITS {
        let contents = (0..FILES_PER_COMMIT)
            .map(|index| {
                let file = (commit * 7 + index) % FILES;

                (file, text(file, commit))
            })
            .collect_vec();
        let changes = contents
            .iter()
            .map(|(file, content)| (paths[*file].as_str(), Some(content.as_str())))
            .collect_vec();
        let description = formatdoc! {"
            commit {commit}

            A body line.
        "};
        parent = repo.commit(&[&parent], &description, &changes);
    }

    let working_copy = repo.commit(&[&parent], "the agent's work", &[]);
    repo.edit(&working_copy);

    let runtime = tokio::runtime::Runtime::new().expect("the runtime starts");
    let stacks = runtime.block_on(async {
        let config = Config::from_environment().with_user_config([]);
        let workspace = Workspace::open(repo.root(), config).await.expect("the workspace opens");
        let mut live = workspace.open_live(Range::default()).await.expect("the stack loads");
        let mut stacks = Vec::new();
        for version in [1, 2] {
            repo.write("notes.md", &format!("version {version}\n"));
            let snapshot = Notification {
                repository_changed: false,
                paths: ChangedPaths::Unknown,
            };
            let stack = live.apply(snapshot).await.expect("the snapshot succeeds");
            stacks.push(stack.expect("the snapshot finds the new file"));
        }

        stacks
    });
    let stacks = <[Stack; 2]>::try_from(stacks).expect("the loop takes two snapshots");
    let fixture = Fixture {
        root: repo.root().to_owned(),
        stacks,
    };
    assert!(FIXTURE.set(fixture).is_ok(), "the fixture is built once");

    repo
}

/// The app on the fixture's repository, with its diffs ready, on the runtime that runs the app's work.
fn launch() -> (tokio::runtime::Runtime, BenchApp) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("the runtime starts");
    let mut harness = runtime.block_on(BenchApp::launch(&fixture().root));
    harness.draw();

    (runtime, harness)
}

fn fixture() -> &'static Fixture {
    FIXTURE.get().expect("`main` builds the fixture")
}

/// The version `version` of the file at `file`: every line names the file, and every 40th line the version.
fn text(file: usize, version: usize) -> String {
    (0..LINES)
        .map(|index| {
            if index % CHANGE_EVERY == CHANGE_EVERY / 2 {
                format!("    let value_{index} = compute(v{version}, f{file}, {index});\n")
            } else {
                format!("    let value_{index} = compute(line, f{file}, {index});\n")
            }
        })
        .collect()
}

const COMMITS: usize = 200;
const FILES_PER_COMMIT: usize = 20;
const FILES: usize = 200;
const LINES: usize = 400;
const CHANGE_EVERY: usize = 40;
