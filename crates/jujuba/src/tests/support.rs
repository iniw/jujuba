use crossterm::event::KeyCode;
use itertools::Itertools as _;
use repo_fixture::TestRepo;

use super::TestApp;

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

/// Writes the comment `body` on the selection.
pub(super) async fn write_comment(app: &mut TestApp, body: &str) {
    app.write_comment(body).await;
}

/// The frames that show a row of a Rust file without its syntax: a `fn` that isn't drawn as a keyword.
pub(super) fn frames_without_syntax(app: &mut TestApp, frames: &mut Vec<String>) {
    let keyword = crate::syntax_style(syntax::Kind::Keyword).fg;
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
pub(super) fn incompleteness(app: &mut TestApp) -> Option<String> {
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
pub(super) async fn press_checking_frames(app: &mut TestApp, code: KeyCode, regressions: &mut Vec<String>) {
    let mut complete = incompleteness(app).is_none();
    app.key_ahead(code);
    let mut check = |app: &mut TestApp| {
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
