use std::path::Path;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use itertools::Itertools as _;
use jujuba::{
    App, Event, Options,
    models::{
        DiffItem, DiffPane, DiffSide, DiffText, FilesLine, FilesPane, PaneModel, PathStep, RowSides, SelectionModel,
        Shown, SideLine, StackLine, StackPane,
    },
};
use keymap::Key;
use model::{ChangeId, Side};
use ratatui::style::{Color, Modifier, Style};
use repo_fixture::TestRepo;
use review::Progress;

use crate::{Harness, Screen};

/// A repository with two commits on `trunk()`, the newer of which is the working-copy commit.
pub(super) fn stack() -> TestRepo {
    TestRepo::build_once(|| {
        let mut repo = TestRepo::init();
        let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("src/lib.rs", Some("fn a() {}\n"))]);
        repo.set_trunk(&trunk);
        let first = repo.commit(
            &[&trunk],
            "first: add b",
            &[("src/lib.rs", Some("fn a() {}\nfn b() {}\n"))],
        );
        let second = repo.commit(&[&first], "second: add c", &[("src/c.rs", Some("fn c() {}\n"))]);
        repo.edit(&second);

        repo
    })
}

/// A repository with two commits on `trunk()`. The older one has a description of two paragraphs, changes the lines 2
/// and 18 of `src/a.rs`, in two hunks, and adds `src/b.rs`; the newer one, the working-copy commit, changes `src/b.rs`
/// and adds `c.rs`.
pub(super) fn round_trips() -> TestRepo {
    TestRepo::build_once(|| {
        let mut repo = TestRepo::init();
        let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("src/a.rs", Some(&lines(&[])))]);
        repo.set_trunk(&trunk);
        let first = repo.commit(
            &[&trunk],
            "first: change a and add b\n\nThe body says why.",
            &[
                (
                    "src/a.rs",
                    Some(&lines(&[(2, "let two = 2;"), (18, "let eighteen = 18;")])),
                ),
                ("src/b.rs", Some("fn b() {}\n")),
            ],
        );
        let second = repo.commit(
            &[&first],
            "second: add c",
            &[
                ("src/b.rs", Some("fn b() {}\nfn b2() {}\n")),
                ("c.rs", Some("fn c() {}\n")),
            ],
        );
        repo.edit(&second);

        repo
    })
}

/// A repository whose working-copy commit, on `trunk()`, changes every 20th line of the file `f`, from line 10, in 15
/// hunks, under an older commit that adds the file `g`.
pub(super) fn spaced_hunks() -> TestRepo {
    TestRepo::build_once(|| {
        let text = |changed: bool| {
            (1..=300)
                .map(|line| match changed && line % 20 == 10 {
                    true => format!("changed {line}\n"),
                    false => format!("line {line}\n"),
                })
                .collect::<String>()
        };
        let mut repo = TestRepo::init();
        let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("f", Some(&text(false)))]);
        repo.set_trunk(&trunk);
        let older = repo.commit(&[&trunk], "older", &[("g", Some("g\n"))]);
        let commit = repo.commit(&[&older], "spaced hunks", &[("f", Some(&text(true)))]);
        repo.edit(&commit);

        repo
    })
}

/// A repository whose working-copy commit, on `trunk()`, adds the file at `path` with `content`.
pub(super) fn one_file(path: &str, content: &str) -> TestRepo {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(&[&trunk], "one file", &[(path, Some(content))]);
    repo.edit(&commit);

    repo
}

/// A repository whose working-copy commit, on `trunk()`, changes two files.
pub(super) fn two_files() -> TestRepo {
    TestRepo::build_once(|| {
        let mut repo = TestRepo::init();
        let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
        repo.set_trunk(&trunk);
        let commit = repo.commit(
            &[&trunk],
            "two files",
            &[("a.rs", Some("fn a() {}\n")), ("b.rs", Some("fn b() {}\n"))],
        );
        repo.edit(&commit);

        repo
    })
}

/// A repository whose one commit on `trunk()` adds three files of one line each.
pub(super) fn three_files() -> TestRepo {
    TestRepo::build_once(|| {
        let mut repo = TestRepo::init();
        let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
        repo.set_trunk(&trunk);
        let commit = repo.commit(
            &[&trunk],
            "three files",
            &[("a.rs", Some("a\n")), ("b.rs", Some("b\n")), ("c.rs", Some("c\n"))],
        );
        repo.edit(&commit);

        repo
    })
}

/// A repository whose working-copy commit, on `trunk()`, changes the lines 2 and 18 of the file `f`, in two hunks.
pub(super) fn two_hunks() -> TestRepo {
    TestRepo::build_once(|| {
        let mut repo = TestRepo::init();
        let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("f", Some(&lines(&[])))]);
        repo.set_trunk(&trunk);
        let commit = repo.commit(
            &[&trunk],
            "two hunks",
            &[("f", Some(&lines(&[(2, "two"), (18, "eighteen")])))],
        );
        repo.edit(&commit);

        repo
    })
}

/// A repository whose stack has three commits, `oldest`, `middle` and `newest`, each of which adds one file, `o`, `m`
/// and `n`, with the short change IDs of the three commits.
pub(super) fn three_commits() -> (TestRepo, [String; 3]) {
    let repo = TestRepo::build_once(|| {
        let mut repo = TestRepo::init();
        let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
        repo.set_trunk(&trunk);
        let oldest = repo.commit(&[&trunk], "oldest", &[("o", Some("o\n"))]);
        let middle = repo.commit(&[&oldest], "middle", &[("m", Some("m\n"))]);
        let newest = repo.commit(&[&middle], "newest", &[("n", Some("n\n"))]);
        repo.edit(&newest);

        repo
    });
    let changes = ["oldest", "middle", "newest"]
        .map(|description| repo.find(description).change_id().to_string()[..4].to_owned());

    (repo, changes)
}

/// A repository whose working-copy commit, on `trunk()`, changed `a`, and then the agent rewrote it to add `b`, so that
/// its evolution has two versions.
pub(super) fn rewritten_commit() -> TestRepo {
    TestRepo::build_once(|| {
        let mut repo = TestRepo::init();
        let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("a", Some("1\n"))]);
        repo.set_trunk(&trunk);
        let first = repo.commit(&[&trunk], "change", &[("a", Some("2\n"))]);
        let rewritten = repo.rewrite(&first, &[("b", Some("added later\n"))]);
        repo.edit(&rewritten);

        repo
    })
}

/// A series of three commits that change a file that trunk has, `lib.rs`, and a file that the first commit adds,
/// `a.rs`. In `lib.rs`, the first two change lines close enough to share a hunk, and the third a line far below. In
/// `a.rs`, the second changes its first line, and the third its last line. The working-copy commit is on the third.
pub(super) fn series() -> TestRepo {
    TestRepo::build_once(|| {
        let mut repo = TestRepo::init();
        // The lines `// {name} 1` to `// {name} {count}`, with the changes of `changed` by line number.
        let lines = |name: &str, count: usize, changed: &[(usize, &str)]| {
            (1..=count)
                .map(|line| match changed.iter().find(|(number, _)| *number == line) {
                    Some((_, text)) => format!("{text}\n"),
                    None => format!("// {name} {line}\n"),
                })
                .join("")
        };
        let trunk = repo.commit(
            &[&repo.root_commit()],
            "trunk",
            &[("lib.rs", Some(&lines("lib", 20, &[])))],
        );
        repo.set_trunk(&trunk);
        let first = repo.commit(
            &[&trunk],
            "first",
            &[
                ("lib.rs", Some(&lines("lib", 20, &[(2, "fn two() {}")]))),
                ("a.rs", Some(&lines("a", 10, &[]))),
            ],
        );
        let second = repo.commit(
            &[&first],
            "second",
            &[
                (
                    "lib.rs",
                    Some(&lines("lib", 20, &[(2, "fn two() {}"), (3, "fn three() {}")])),
                ),
                ("a.rs", Some(&lines("a", 10, &[(1, "fn one() {}")]))),
            ],
        );
        let third = repo.commit(
            &[&second],
            "third",
            &[
                (
                    "lib.rs",
                    Some(&lines(
                        "lib",
                        20,
                        &[(2, "fn two() {}"), (3, "fn three() {}"), (15, "fn fifteen() {}")],
                    )),
                ),
                (
                    "a.rs",
                    Some(&lines("a", 10, &[(1, "fn one() {}"), (10, "fn ten() {}")])),
                ),
            ],
        );
        let working_copy = repo.commit(&[&third], "working copy", &[]);
        repo.edit(&working_copy);

        repo
    })
}

/// A repository whose working-copy commit changes `src/lib.rs` from `old` to `new`.
pub(super) fn rust_change(old: &str, new: &str) -> TestRepo {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("src/lib.rs", Some(old))]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(&[&trunk], "change", &[("src/lib.rs", Some(new))]);
    repo.edit(&commit);

    repo
}

/// A repository whose two commits on `trunk()` each change five Rust files, `src/f00.rs` to `src/f04.rs`, of eight
/// lines, so that each file has removed, added and context rows.
pub(super) fn rust_files() -> TestRepo {
    TestRepo::build_once(|| rust_commits(5, 8, &["first", "second"]))
}

/// A repository with one commit on `trunk()` that changes twelve Rust files, `src/f00.rs` to `src/f11.rs`, more than
/// the diff pane highlights ahead of the selected one.
pub(super) fn many_rust_files() -> TestRepo {
    TestRepo::build_once(|| rust_commits(12, 4, &["first"]))
}

/// A repository with a commit on `trunk()` for each of `descriptions`, the newest of which is the working-copy commit.
/// Each changes every other line of `files` Rust files of `lines` lines, which `trunk()` adds.
fn rust_commits(files: usize, lines: usize, descriptions: &[&str]) -> TestRepo {
    let content = |file: usize, version: usize| -> String {
        (0..lines)
            .map(|line| {
                format!(
                    "fn f{file:02}_{line}() -> u32 {{ {} }}\n",
                    line + 10 * version * (line % 2)
                )
            })
            .collect()
    };
    let paths = (0..files).map(|file| format!("src/f{file:02}.rs")).collect_vec();
    let mut repo = TestRepo::init();
    let mut parent = repo.root_commit();
    for (version, description) in ["trunk"].iter().chain(descriptions).enumerate() {
        let contents = (0..files).map(|file| content(file, version)).collect_vec();
        let changes = paths
            .iter()
            .zip(&contents)
            .map(|(path, content)| (path.as_str(), Some(content.as_str())))
            .collect_vec();
        parent = repo.commit(&[&parent], description, &changes);
        if version == 0 {
            repo.set_trunk(&parent);
        }
    }
    repo.edit(&parent);

    repo
}

/// A repository with two commits of Rust files on `trunk()`, each rewritten twice, so that each has three evolution
/// entries.
pub(super) fn rewritten_rust_files() -> TestRepo {
    let content = |name: &str, version: usize| -> String {
        (0..12)
            .map(|line| format!("fn {name}_{line}() -> u32 {{ {} }}\n", line + 10 * version * (line % 3)))
            .collect()
    };
    let mut repo = TestRepo::init();
    let trunk = repo.commit(
        &[&repo.root_commit()],
        "trunk",
        &[
            ("src/a.rs", Some(&content("a", 0))),
            ("src/b.rs", Some(&content("b", 0))),
        ],
    );
    repo.set_trunk(&trunk);
    let mut older = repo.commit(&[&trunk], "older", &[("src/a.rs", Some(&content("a", 1)))]);
    for version in 2..4 {
        older = repo.rewrite(&older, &[("src/a.rs", Some(&content("a", version)))]);
    }
    let mut newer = repo.commit(&[&older], "newer", &[("src/b.rs", Some(&content("b", 1)))]);
    for version in 2..4 {
        newer = repo.rewrite(&newer, &[("src/b.rs", Some(&content("b", version)))]);
    }
    repo.edit(&newer);

    repo
}

/// A repository with twelve commits on `trunk()`, the newest of which is the working-copy commit, each adding a Rust
/// file named after its index.
pub(super) fn rust_stack() -> TestRepo {
    TestRepo::build_once(|| {
        let mut repo = TestRepo::init();
        let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
        repo.set_trunk(&trunk);
        let mut parent = trunk;
        for index in 0..12 {
            let path = format!("src/c{index:02}.rs");
            let content: String = (0..6).map(|line| format!("fn c{index:02}_{line}() {{}}\n")).collect();
            parent = repo.commit(&[&parent], &format!("commit {index:02}"), &[(&path, Some(&content))]);
        }
        repo.edit(&parent);

        repo
    })
}

/// A repository whose working-copy commit changes the lines [`CHANGED`] of the file `f` of 120 lines, and the line 5
/// of the file `a` of 30 lines, above it in the commit.
pub(super) fn changed_lines() -> TestRepo {
    TestRepo::build_once(|| {
        let changed = CHANGED.collect_vec();
        let mut repo = TestRepo::init();
        let trunk = repo.commit(
            &[&repo.root_commit()],
            "trunk",
            &[
                ("a", Some(&numbered_lines(1..=30, &[]))),
                ("f", Some(&numbered_lines(1..=120, &[]))),
            ],
        );
        repo.set_trunk(&trunk);
        let commit = repo.commit(
            &[&trunk],
            "change",
            &[
                ("a", Some(&numbered_lines(1..=30, &[5]))),
                ("f", Some(&numbered_lines(1..=120, &changed))),
            ],
        );
        repo.edit(&commit);

        repo
    })
}

/// The lines of `f` that the working-copy commit of [`changed_lines`] changes, in one hunk taller than the diff pane.
pub(super) const CHANGED: std::ops::RangeInclusive<usize> = 60..=100;

/// A stack whose older commit, "first", changes `l2` of `f` and adds a line `tmp` after `l15`, and whose newer
/// commit, "second", removes `tmp` and changes `l18`. Together they change `l2` and `l18`: the older commit's hunk of
/// `tmp` shows nowhere in their combined diff.
pub(super) fn added_then_removed() -> TestRepo {
    TestRepo::build_once(|| {
        let mut repo = TestRepo::init();
        let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("f", Some(&lines(&[])))]);
        repo.set_trunk(&trunk);
        let first = repo.commit(
            &[&trunk],
            "first",
            &[("f", Some(&lines(&[(2, "X2"), (15, "l15\ntmp")])))],
        );
        let second = repo.commit(&[&first], "second", &[("f", Some(&lines(&[(2, "X2"), (18, "Y18")])))]);
        repo.edit(&second);

        repo
    })
}

/// A repository with one commit on `trunk()` whose files are in nested folders: `Cargo.toml`, then `src/a/x.rs`,
/// `src/a/y.rs` and `src/b.rs`. Its files pane lists the description, `Cargo.toml`, `src/`, `a/`, `x.rs`, `y.rs` and
/// `b.rs`, so from the commit, `l` and then `j` once per row selects each row in turn.
pub(super) fn folders() -> TestRepo {
    TestRepo::build_once(|| {
        let mut repo = TestRepo::init();
        let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
        repo.set_trunk(&trunk);
        let commit = repo.commit(
            &[&trunk],
            "nested",
            &[
                ("Cargo.toml", Some("[package]\n")),
                ("src/a/x.rs", Some("fn x() {}\n")),
                ("src/a/y.rs", Some("fn y() {}\n")),
                ("src/b.rs", Some("fn b() {}\n")),
            ],
        );
        repo.edit(&commit);

        repo
    })
}

/// A repository whose working-copy commit makes `changes` on top of a trunk with the file `old`.
pub(super) fn renaming(changes: &[(&str, Option<&str>)]) -> TestRepo {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("old", Some(&ten_lines("old")))]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(&[&trunk], "rename", changes);
    repo.edit(&commit);

    repo
}

/// Twenty lines, `l1` to `l20`, with the replacements `changes` of some lines, such as `(2, "two")`.
pub(super) fn lines(changes: &[(usize, &str)]) -> String {
    (1..=20)
        .map(|line| {
            let text = changes
                .iter()
                .find(|(changed, _)| *changed == line)
                .map_or_else(|| format!("l{line}"), |(_, text)| (*text).to_owned());
            format!("{text}\n")
        })
        .collect()
}

/// The lines `lines` of a file, `line N`, with the lines of `changed` as `line N changed`.
pub(super) fn numbered_lines(lines: std::ops::RangeInclusive<usize>, changed: &[usize]) -> String {
    lines
        .map(|line| match changed.contains(&line) {
            true => format!("line {line} changed\n"),
            false => format!("line {line}\n"),
        })
        .collect()
}

/// Ten lines of a file, long enough for jj to tell its copies, each with `marker`.
pub(super) fn ten_lines(marker: &str) -> String {
    (1..=10).map(|line| format!("line {line} of {marker}\n")).collect()
}

/// Presses the keys of the characters of `keys`, where `\x1b` is `esc`, `\r` is `enter` and `\x7f` is `backspace`, and
/// waits until the app is idle.
pub(super) async fn press(app: &mut Harness, keys: &str) {
    for key in keys.chars() {
        match key {
            '\x1b' => app.key(KeyCode::Esc).await,
            '\r' => app.key(KeyCode::Enter).await,
            '\x7f' => app.key(KeyCode::Backspace).await,
            key => app.keys(&key.to_string()).await,
        }
    }
}

/// Presses `code` without waiting until the app is idle, as when the user types ahead.
pub(super) fn key_ahead(app: &mut Harness, code: KeyCode) {
    app.send_key(code, KeyModifiers::NONE);
}

/// Writes the comment `body` on the selection.
pub(super) async fn write_comment(app: &mut Harness, body: &str) {
    app.keys("cc").await;
    app.type_text(body).await;
    app.key(KeyCode::Enter).await;
}

/// Closes `app` and starts the app again in the workspace at `root`, with the state directory `state_dir` where the
/// closed app saved its review and its view.
pub(super) async fn restart(app: Harness, root: &Path, state_dir: &Path) -> Harness {
    app.close().await;
    Harness::launch_in(root, state_dir).await
}

/// Handles the events that arrive, but holds back those that `hold` accepts, until an event arrives that `last`
/// accepts, and returns the held events, oldest first, so that the test chooses when and in which order the app gets
/// them.
pub(super) async fn hold_events(
    app: &mut Harness,
    mut hold: impl FnMut(&Event) -> bool,
    mut last: impl FnMut(&Event) -> bool,
) -> Vec<Event> {
    let mut held = Vec::new();
    loop {
        let event = app.next_result().await;
        let is_last = last(&event);
        if hold(&event) {
            held.push(event);
        } else {
            app.handle(event);
        }
        if is_last {
            return held;
        }
    }
}

/// Handles the events that arrive until a new stack arrives, after the agent wrote a file, but holds back the diffs
/// that the workers prepare, and returns them, so that the panes can't draw the new stack complete until the test
/// hands the diffs over.
pub(super) async fn reload_holding_diffs(app: &mut Harness) -> Vec<Event> {
    hold_events(
        app,
        |event| matches!(event, Event::Diffed(_)),
        |event| matches!(event, Event::StackLoaded(_)),
    )
    .await
}

/// Starts the app with `options`, as [`Harness::launch_with`] does, but holds back the review that the store read, or
/// the store's failure, and the stacks, until both the review and a stack arrived. Then it hands the app the stacks
/// before the review if `stack_first`, as when the store opens slowly, or else after it, as when the store opens before
/// the jj task loads the first stack, and waits until the app is idle.
pub(super) async fn launch_in_order(options: Options, stack_first: bool) -> Harness {
    let mut app = Harness::start(options);
    let (mut review, mut stack) = (false, false);
    let mut events = hold_events(
        &mut app,
        |event| matches!(event, Event::ReviewLoaded(_) | Event::StackLoaded(_)),
        |event| {
            review |= matches!(event, Event::ReviewLoaded(_));
            stack |= matches!(event, Event::StackLoaded(_));
            review && stack
        },
    )
    .await;
    // The sort is stable, so the stacks keep their order.
    events.sort_by_key(|event| matches!(event, Event::ReviewLoaded(_)) == stack_first);
    for event in events {
        app.handle(event);
    }
    app.settle().await;

    app
}

/// A step of a selection path after its commit, borrowing string slices so tests can compare paths without building
/// `RepoPath` values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step<'a> {
    Description,
    File(&'a str),
    Folder(&'a str),
    Hunk(usize, usize),
    Line(Side, u32),
    Token(usize),
}

/// The steps of the selection's head after its commit.
pub(super) fn head_after_commit(app: &App) -> Vec<Step<'_>> {
    SelectionModel::new(app)
        .head
        .0
        .into_iter()
        .filter_map(|step| match step {
            PathStep::Commit(_) => None,
            PathStep::Description => Some(Step::Description),
            PathStep::File(path) => Some(Step::File(path.as_ref())),
            PathStep::Folder(path) => Some(Step::Folder(path.as_ref())),
            PathStep::Hunk { index, count } => Some(Step::Hunk(index, count)),
            PathStep::Line { side, number } => Some(Step::Line(side, number.get())),
            PathStep::Token(index) => Some(Step::Token(index)),
        })
        .collect()
}

/// The change ID of the commit step of the selection's head.
pub(super) fn head_commit(app: &App) -> Option<&ChangeId> {
    SelectionModel::new(app).head.0.into_iter().find_map(|step| match step {
        PathStep::Commit(label) => Some(label.id),
        _ => None,
    })
}

/// All lines of `pane`, from its first line to its last.
pub(super) fn pane_lines<P: PaneModel>(pane: &P) -> impl Iterator<Item = P::Line> + '_ {
    (0..pane.len()).filter_map(|index| pane.line(index))
}

/// The progress of the commit with `title` in the stack pane.
pub(super) fn commit_progress(app: &App, title: &str) -> Option<Progress> {
    let stack = StackPane::new(app);
    pane_lines(&stack).find_map(|line| match line {
        StackLine::Commit {
            title: shown, progress, ..
        } if shown == title => progress,
        _ => None,
    })
}

/// The progress of the file at `path` in the files pane.
pub(super) fn file_progress(app: &App, path: &str) -> Option<Progress> {
    let files = FilesPane::new(app);
    pane_lines(&files).find_map(|line| match line {
        FilesLine::File { path: shown, row, .. } if shown.as_ref() == path => row.progress,
        _ => None,
    })
}

/// The progress of the folder at `path` in the files pane.
pub(super) fn folder_progress(app: &App, path: &str) -> Option<Progress> {
    let files = FilesPane::new(app);
    pane_lines(&files).find_map(|line| match line {
        FilesLine::Folder { path: shown, row, .. } if shown.as_ref() == path => row.progress,
        _ => None,
    })
}

/// Whether the diff pane shows the file at `path`, either alone in its header or as a file header line.
pub(super) fn diff_shows_file(app: &App, path: &str) -> bool {
    let diff = DiffPane::new(app);
    if matches!(diff.header().shown, Shown::File(file) if file.path.as_ref() == path) {
        return true;
    }

    pane_lines(&diff).any(|line| {
        matches!(
            line.item,
            DiffItem::FileHeader { file, .. } if file.path.as_ref() == path
        )
    })
}

/// A known [`Progress`] of `reviewed` out of `total` hunks.
pub(super) fn progress(reviewed: usize, total: usize) -> Progress {
    assert!(reviewed <= total, "reviewed ({reviewed}) must not exceed total ({total})");

    (0..total).map(|index| Progress::of_hunk(index < reviewed)).sum()
}

/// A plain [`Key`] with no modifiers, for matching on [`jujuba::Warning`] notices.
pub(super) fn key(code: KeyCode) -> Key {
    Key::from(KeyEvent::from(code))
}

/// All diff text lines that the diff pane shows, from both inline and split rows.
pub(super) fn diff_texts(app: &App) -> Vec<DiffText<'_>> {
    fn side_text(side: DiffSide<'_>) -> Option<DiffText<'_>> {
        match side.line {
            SideLine::Text(text) => Some(text),
            SideLine::Empty | SideLine::Loading => None,
        }
    }

    let diff = DiffPane::new(app);
    pane_lines(&diff)
        .flat_map(|line| match line.item {
            DiffItem::Rows {
                sides: RowSides::Inline(side),
                ..
            } => side_text(side).into_iter().collect_vec(),
            DiffItem::Rows {
                sides: RowSides::Split { old, new },
                ..
            } => [side_text(old), side_text(new)].into_iter().flatten().collect_vec(),
            _ => Vec::new(),
        })
        .collect()
}

/// The statusline, the screen's last row.
pub(super) fn statusline(app: &mut Harness) -> String {
    app.screen().to_string().lines().last().unwrap_or_default().to_owned()
}

/// The statusline's path to the focus, at its start. The notice and the modes are at least three columns after it.
pub(super) fn focus_path(app: &mut Harness) -> String {
    let status = statusline(app);
    let start = status.trim_start().split("   ").next().unwrap_or_default();

    start.split(" · ").next().unwrap_or_default().to_owned()
}

/// The statusline's open modes at its end, from the innermost one, such as `EXTEND ‹ NORMAL`. They are at least three
/// columns after the path or the notice, and only two columns apart.
pub(super) fn statusline_modes(app: &mut Harness) -> String {
    let status = statusline(app);
    let modes = status.trim_end().rsplit("   ").next().unwrap_or_default();

    modes.split('‹').map(str::trim).join(" ‹ ")
}

/// The title of the pane or panel whose border has the colour of the focus, such as `Stack` or `Unreviewed`.
pub(super) fn focused_title(app: &mut Harness) -> Option<String> {
    app.cells().into_iter().find_map(|row| {
        let left = row
            .iter()
            .position(|(symbol, style)| symbol == "┌" && style.fg == Some(jujuba::FOCUS_BORDER_COLOR))?;
        // The title follows the corner and a space.
        let title = row[left + 2..]
            .iter()
            .map(|(symbol, _)| symbol.as_str())
            .take_while(|&symbol| symbol != " ")
            .collect();
        Some(title)
    })
}

/// The row of the stack pane that lists the commit of the focus, which the statusline names by its change ID.
pub(super) fn focused_commit_row(app: &mut Harness) -> String {
    let path = focus_path(app);
    let change = format!(" {} ", path.split(" › ").next().unwrap_or_default());

    app.screen()
        .pane("Stack")
        .rows
        .into_iter()
        .find(|row| row.contains(&change))
        .unwrap_or_default()
}

/// Whether the diff pane shows the entry of `path`, as [`entry_fields`] finds it.
pub(super) fn shows_entry(screen: &Screen, path: &str) -> bool {
    entry_fields(screen, path).is_some()
}

/// The fields that the diff pane shows of the entry of `path`, a file's path or a description's label: those of the
/// row that starts the entry, or those of the pane's header while it shows the entry alone, such as
/// `["Diff", "0/1", "+ 1 − 0", "src/lib.rs"]`.
pub(super) fn entry_fields(screen: &Screen, path: &str) -> Option<Vec<String>> {
    let pane = screen.pane("Diff");
    let fields = |text: &str, separator| {
        text.split(separator)
            .map(str::trim)
            .filter(|field| !field.is_empty())
            .map(str::to_owned)
            .collect_vec()
    };
    let header = fields(&pane.header, " · ");
    let rows = pane
        .rows
        .into_iter()
        .filter_map(|line| Some(fields(line.trim_start().strip_prefix('▸')?, "  ")))
        .collect_vec();

    rows.into_iter()
        .chain([header])
        .find(|fields| fields.iter().any(|field| field == path))
}

/// The rows of the files pane with their counts and labels.
pub(super) fn files_rows(app: &mut Harness) -> Vec<String> {
    app.screen()
        .pane("Files")
        .rows
        .iter()
        .map(|row| row.split('┊').flat_map(str::split_whitespace).join(" "))
        .take_while(|row| !row.is_empty())
        .filter(|row| !row.starts_with('─'))
        .collect()
}

/// The row after the first of `rows` that shows `text`, such as the rows of a pane or the lines of a screen.
pub(super) fn row_after(rows: impl IntoIterator<Item = impl AsRef<str>>, text: &str) -> Option<String> {
    rows.into_iter()
        .skip_while(|row| !row.as_ref().contains(text))
        .nth(1)
        .map(|row| row.as_ref().to_owned())
}

/// The style of the first cell of `text` from the start of `line`, in the first row that shows `line`.
pub(super) fn style_in_line(app: &mut Harness, line: &str, text: &str) -> Style {
    let screen = app.screen().to_string();
    let (row, shown) = screen
        .lines()
        .enumerate()
        .find(|(_, shown)| shown.contains(line))
        .expect("the screen shows the line");
    let start = shown.find(line).expect("the row shows the line");
    let at = start + shown[start..].find(text).expect("the line shows the text");
    // Each row of the screen's text starts with the mark of a selected row or a space, which isn't a cell.
    let column = shown[..at].chars().count() - 1;

    app.cells()[row][column].1
}

/// Whether the first cell of `text` in the first row that shows `line` is underlined, as the text that a comment refers
/// to is.
pub(super) fn is_commented(app: &mut Harness, line: &str, text: &str) -> bool {
    style_in_line(app, line, text)
        .add_modifier
        .contains(Modifier::UNDERLINED)
}

/// The background of the first row of the pane whose header starts with `pane` that shows `text`, as the cell after
/// the pane's left border has it.
pub(super) fn row_background(app: &mut Harness, pane: &str, text: &str) -> Color {
    let corner = app
        .position_of(&format!("┌ {pane}"))
        .unwrap_or_else(|| panic!("the screen shows no pane {pane}:\n{}", app.screen()));
    let cells = app.cells();
    let (left, top) = (usize::from(corner.x), usize::from(corner.y));
    let right = (left..cells[top].len())
        .find(|&column| cells[top][column].0 == "┐")
        .expect("a pane's top border ends with a corner");
    let row = cells[top + 1..]
        .iter()
        .take_while(|row| row[left].0 != "└")
        .find(|row| {
            row[left + 1..right]
                .iter()
                .map(|(symbol, _)| symbol.as_str())
                .join("")
                .contains(text)
        })
        .unwrap_or_else(|| panic!("the pane {pane} shows no row with {text:?}:\n{}", app.screen()));

    row[left + 1].1.bg.unwrap_or(Color::Reset)
}

/// The place of the search list's selected match among the matches, as its panel's header says it, such as `2/3`.
pub(super) fn search_place(app: &mut Harness) -> String {
    let header = app.screen().pane("Search").header;
    header.split(" · ").nth(1).unwrap_or_default().trim().to_owned()
}

/// The version that the diff pane shows, as its header names it, such as `Version 2 of 3` or `Since your review`, or an
/// empty string while it shows the full commit.
pub(super) fn evolution_place(app: &mut Harness) -> String {
    let screen = app.screen().to_string();
    screen
        .lines()
        .find_map(|line| Some(line.split_once("┌ Diff · ")?.1.split(" · ").next()?.to_owned()))
        .filter(|field| field.starts_with("Version ") || field == "Since your review")
        .unwrap_or_default()
}

/// The number of comments in view, which the header of the comments list says, such as `3` in `Comments · 0/3`,
/// while the list panel shows the list.
pub(super) fn comment_count(screen: &Screen) -> String {
    let header = screen.pane("Comments").header;

    header.rsplit('/').next().unwrap_or_default().to_owned()
}

/// Marks every commit of `series` as reviewed, from the stack pane, which leaves the selection on the third commit.
pub(super) async fn review_the_series(app: &mut Harness) {
    app.resize(160, 40);
    app.keys("rrrr").await;
    let screen = app.screen();
    assert!(screen.pane("Stack").header.contains(" 10/10 "), "{screen}");
    assert!(screen.pane("Diff").rows[1].contains("third"), "{screen}");
}

/// The frames that show a row of a Rust file without its syntax: a `fn` that isn't drawn as a keyword.
pub(super) fn frames_without_syntax(app: &mut Harness, frames: &mut Vec<String>) {
    let keyword = jujuba::syntax_style(syntax::Kind::Keyword).fg;
    let cells = app.cells();
    let plain = cells.iter().any(|row| {
        row.windows(3).any(|cells| {
            let [(f, style), (n, _), (space, _)] = cells else {
                return false;
            };
            f == "f" && n == "n" && space == " " && style.fg != keyword
        })
    });
    if plain {
        frames.push(app.screen().to_string());
    }
}

/// Why `app`'s frame is less than complete: a pane that waits for its content, or a row without its syntax.
pub(super) fn incompleteness(app: &mut Harness) -> Option<String> {
    let screen = app.screen();
    let mut frames = Vec::new();
    frames_without_syntax(app, &mut frames);
    let waits = ["Diffing…", "listing", "││  …"]
        .into_iter()
        .find(|text| screen.contains(text))
        .map(|text| format!("it shows “{text}”"));
    // The files pane lists nothing until it has the entries of the commit.
    let files = screen.pane("Files");
    let files_pane_waits =
        (!files.header.is_empty() && files.rows.is_empty()).then(|| "the files pane is empty".to_owned());

    match (waits.or(files_pane_waits), frames.is_empty()) {
        (Some(reason), _) => Some(format!("{reason}:\n{screen}")),
        (None, false) => Some(format!("a row has no syntax:\n{screen}")),
        (None, true) => None,
    }
}

/// Presses `code` as the event loop gets it, and until the app is idle, adds to `regressions` each frame that is less
/// complete than the frame before it.
pub(super) async fn press_checking_frames(app: &mut Harness, code: KeyCode, regressions: &mut Vec<String>) {
    let mut complete = incompleteness(app).is_none();
    key_ahead(app, code);
    let mut check = |app: &mut Harness| {
        let incomplete = incompleteness(app);
        if let Some(reason) = &incomplete
            && complete
        {
            regressions.push(format!("after {code:?}, {reason}"));
        }
        complete = incomplete.is_none();
    };
    check(app);
    app.settle_checking(&mut check).await;
}

/// The view state that the app saved in the store for the default workspace, encoded as the store keeps it, if it saved
/// one.
pub(super) async fn saved_view_state(app: &Harness) -> Option<Vec<u8>> {
    let state_dir = app._state_dir.as_ref().expect("the harness made the state directory");
    let store = saved_store(state_dir.path()).await?;
    let state = store.ui_state("view default").await.expect("the store reads");
    store.close().await;

    state
}

/// The comments that the store holds for the app with the state directory `state_dir`.
pub(super) async fn saved_comments(state_dir: &Path) -> Vec<review::Comment> {
    let store = saved_store(state_dir).await.expect("the app made the store");
    let comments = store.comments().await.expect("the store reads");
    store.close().await;

    comments
}

/// The store of the one repository that the app reviewed with the state directory `state_dir`, if the app made it.
async fn saved_store(state_dir: &Path) -> Option<store::Store> {
    let repos = std::fs::read_dir(state_dir.join("jujuba").join("repos")).ok()?;
    let Ok(repo) = repos.exactly_one() else {
        panic!("the app reviews one repository");
    };
    let database = repo.expect("the directory can be read").path().join("review.db");

    Some(store::Store::open(&database, 1000).await.expect("the store opens"))
}
