//! Benchmarks of the work that the app does on every notification and every review step: loading the stack, loading
//! it again after an operation, snapshotting the working copy after a save, diffing a range of commits, listing the
//! evolution of a change and reading a large file. The repositories come from repo-fixture.
//!
//! The allocation columns only count the allocations of the benchmark's thread. Most of the work runs on tokio's
//! threads for blocking work and on the snapshot threads, so they show little of it.

use std::{
    assert_matches,
    cell::{Cell, RefCell},
};

use itertools::Itertools as _;
use model::RepoPath;
use repo::{ChangedPaths, Config, Contents, LiveStack, Notification, Range, Revset, Workspace};
use repo_fixture::TestRepo;
use tokio::runtime::Runtime;

#[global_allocator]
static ALLOCATOR: divan::AllocProfiler = divan::AllocProfiler::system();

fn main() {
    divan::main();
}

/// The number of files in the working copy of the large repository.
const FILES: usize = 20_000;

/// A repository whose working-copy commit is on a trunk of [`FILES`] files in 100 directories, with `dirty` of them
/// changed in the working copy, and whose `.gitignore` file ignores `target/`.
fn large_repo(dirty: usize) -> TestRepo {
    let mut repo = TestRepo::init();

    let mut files = (0..FILES)
        .map(|index| (format!("dir{}/file{index}", index % 100), format!("{index}\n")))
        .collect_vec();
    files.push((".gitignore".to_owned(), "target/\n".to_owned()));
    let changes = files
        .iter()
        .map(|(path, content)| (path.as_str(), Some(content.as_str())))
        .collect_vec();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &changes);
    repo.set_trunk(&trunk);
    let working_copy = repo.commit(&[&trunk], "working copy", &[]);
    repo.edit(&working_copy);

    for (path, _) in files.iter().take(dirty) {
        repo.write(path, "dirty\n");
    }

    repo
}

fn runtime() -> Runtime {
    Runtime::new().expect("the runtime starts")
}

/// Loads a live stack of `range`, and takes the first snapshot.
fn started(runtime: &Runtime, repo: &TestRepo, range: Range) -> LiveStack {
    runtime.block_on(async {
        let workspace = Workspace::open(repo.root(), Config::from_environment().with_user_config([]))
            .await
            .expect("the workspace opens");
        let mut live = workspace.open_live(range).await.expect("the stack loads");
        live.apply(Notification {
            repository_changed: false,
            paths: ChangedPaths::Unknown,
        })
        .await
        .expect("the snapshot succeeds");
        live
    })
}

/// Returns the notification of a change of the working copy at `paths`.
fn written(paths: impl IntoIterator<Item = String>) -> Notification {
    Notification {
        repository_changed: false,
        paths: ChangedPaths::Paths(
            paths
                .into_iter()
                .map(|path| RepoPath::new(path).expect("the path is valid"))
                .collect(),
        ),
    }
}

/// The first load of a stack, with a snapshot that examines all files of the working copy.
#[divan::bench(sample_count = 5)]
fn load_with_full_snapshot(bencher: divan::Bencher) {
    let runtime = runtime();
    let repo = large_repo(0);

    bencher.bench_local(|| started(&runtime, &repo, Range::default()));
}

/// A load after jj wrote an operation that leaves the working copy alone, with `dirty` files that differ from jj's
/// state.
#[divan::bench(sample_count = 20, args = [0, 1000])]
fn reload_after_an_operation(bencher: divan::Bencher, dirty: usize) {
    let runtime = runtime();
    let repo = RefCell::new(large_repo(dirty));
    let mut live = started(&runtime, &repo.borrow(), Range::default());
    let working_copy = repo.borrow().working_copy();
    let count = Cell::new(0);

    bencher
        .with_inputs(|| {
            count.set(count.get() + 1);
            repo.borrow_mut()
                .set_bookmark(&format!("bookmark-{}", count.get()), &working_copy);
        })
        .bench_local_values(|()| {
            runtime
                .block_on(live.apply(Notification {
                    repository_changed: true,
                    paths: ChangedPaths::default(),
                }))
                .expect("the stack loads")
        });
}

/// A snapshot after an editor saved a few files, with `dirty` files that differ from jj's state.
#[divan::bench(sample_count = 20, args = [0, 1000])]
fn snapshot_after_a_save(bencher: divan::Bencher, dirty: usize) {
    let runtime = runtime();
    let repo = large_repo(dirty);
    let mut live = started(&runtime, &repo, Range::default());
    let count = Cell::new(0);

    bencher
        .with_inputs(|| {
            count.set(count.get() + 1);
            let paths = ["dir1/file1", "dir2/file2", "new"];
            for path in paths {
                repo.write(path, &format!("{}\n", count.get()));
            }
            written(paths.map(str::to_owned))
        })
        .bench_local_values(|notification| {
            runtime
                .block_on(live.apply(notification))
                .expect("the snapshot succeeds")
        });
}

/// A notification of 1,000 files that a build wrote in an ignored directory, which needs no snapshot.
#[divan::bench(sample_count = 20)]
fn ignored_writes(bencher: divan::Bencher) {
    let runtime = runtime();
    let repo = large_repo(0);
    let mut live = started(&runtime, &repo, Range::default());
    let paths = (0..1000).map(|index| format!("target/debug/file{index}")).collect_vec();
    for path in &paths {
        repo.write(path, "built\n");
    }

    bencher
        .with_inputs(|| written(paths.iter().cloned()))
        .bench_local_values(|notification| {
            runtime
                .block_on(live.apply(notification))
                .expect("the notification applies")
        });
}

/// The diff of the newest `count` commits of a stack of 300 commits.
#[divan::bench(sample_count = 20, args = [1, 10, 300])]
fn diff_of_commits(bencher: divan::Bencher, count: usize) {
    let runtime = runtime();
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    repo.set_trunk(&trunk);
    let mut head = trunk;
    for index in 0..300 {
        let path = format!("dir{}/file{index}", index % 10);
        let content = format!("{index}\n");
        head = repo.commit(&[&head], "commit", &[(&path, Some(&content))]);
    }
    let range = Range {
        head: Revset::from(head.change_id().to_string()),
        ..Range::default()
    };
    let live = started(&runtime, &repo, range);

    bencher.bench_local(|| {
        runtime
            .block_on(live.stack().diff(0..=count - 1))
            .expect("the commits diff")
    });
}

/// The evolution entries of a change that jj rewrote 100 times, among 1,000 operations: the first time that a stack
/// lists them, and again once the stack keeps them.
#[divan::bench(sample_count = 10, args = [false, true])]
fn evolution(bencher: divan::Bencher, kept: bool) {
    let runtime = runtime();
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    repo.set_trunk(&trunk);
    let other = repo.commit(&[&trunk], "other", &[]);
    let mut change = repo.commit(&[&trunk], "change", &[]);
    for index in 0..1000 {
        let content = format!("{index}\n");
        if index % 10 == 0 {
            change = repo.rewrite(&change, &[("file", Some(&content))]);
        } else {
            repo.rewrite(&other, &[("other", Some(&content))]);
        }
    }
    let range = Range {
        head: Revset::from(change.change_id().to_string()),
        ..Range::default()
    };
    let live = started(&runtime, &repo, range);

    bencher
        .with_inputs(|| {
            // A stack keeps the evolution entries that a walk found, and a stack that loaded anew has none.
            if kept {
                runtime
                    .block_on(live.stack().evolution(0, 1000))
                    .expect("the evolution can be walked");
                live.stack().clone()
            } else {
                started(&runtime, &repo, live.stack().range().clone()).stack().clone()
            }
        })
        .bench_local_values(|stack| {
            runtime
                .block_on(stack.evolution(0, 1000))
                .expect("the evolution can be walked")
        });
}

/// A read of a file of 10 MB.
#[divan::bench(sample_count = 20)]
fn read_of_a_large_file(bencher: divan::Bencher) {
    let runtime = runtime();
    let mut repo = TestRepo::init();
    let content = "0123456789abcdef\n".repeat(10 << 20 >> 4);
    let commit = repo.commit(&[&repo.root_commit()], "commit", &[("large", Some(&content))]);
    repo.edit(&commit);
    let live = started(&runtime, &repo, Range::default());
    let file = &live.stack().commits()[0].files[0];
    let version = file.change.after().expect("the commit adds the file");

    bencher.bench_local(|| {
        let contents = runtime
            .block_on(live.stack().workspace().read(&file.path, version, u64::MAX))
            .expect("the file can be read");
        assert_matches!(contents, Contents::Bytes(bytes) if bytes.len() == content.len());
    });
}
