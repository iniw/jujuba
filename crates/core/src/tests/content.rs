use std::assert_matches;

use indoc::indoc;
use itertools::Itertools as _;
use jujuba_diff::{RowHighlight, RowKind};
use jujuba_model::RepoPath;
use jujuba_repo_fixture::TestRepo;
use jujuba_review::Progress;
use rstest::rstest;
use tempfile::TempDir;

use super::{TestApp, support::*};
use crate::{
    Options, SizeLimits,
    app::PathStep,
    commits::CommitModel,
    content::{ShapeBody, WholeReason},
    view::panes::{DiffItem, PaneModel, RowSides, Shown, SideLine},
};

#[tokio::test(flavor = "multi_thread")]
async fn adversarial_content_shows_escaped_or_summarized() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[]);
    repo.set_trunk(&trunk);
    let long_line = "x".repeat(5 << 20);
    let commit = repo.commit(
        &[&trunk],
        "evil \u{1b}[31mred\0 and \u{202e}reversed",
        &[
            ("binary", Some("\0\u{1}\u{2}")),
            ("long", Some(&long_line)),
            ("controls", Some("a\u{7}b\tc\n")),
        ],
    );
    repo.edit(&commit);
    std::fs::write(repo.root().join("latin1"), b"caf\xe9\n").expect("the file can be written");

    let mut app = TestApp::launch(repo.root()).await;
    app.resize(260, 40);

    // Binary detection is part of the app's diff model.
    for (path, size) in [("binary", 3), ("latin1", 5)] {
        let shape = app
            .shown_file(path)
            .expect("file is listed")
            .diff
            .shape()
            .expect("file is diffed");
        assert_matches!(
            shape.body,
            ShapeBody::Whole {
                reason: WholeReason::Binary,
                old_size: None,
                new_size: Some(actual),
                ..
            } if actual == size
        );
    }

    // Escaping control characters and cutting long lines at the terminal edge are view behaviour.
    let screen = app.screen();
    assert!(screen.contains("1┊evil ^[[31mred^@ and <U+202E>reversed"), "{screen}");
    assert!(
        screen.selected_lines().any(|line| line.contains("evil ^[[31m")),
        "the stack pane's row escapes the title too:\n{screen}"
    );
    assert!(screen.contains("+a^Gb    c"), "{screen}");
    assert!(
        screen.line_with("  ↪┊ xxxxxxxx").is_some(),
        "the long line wraps onto continuation rows:\n{screen}"
    );

    // Turning wrap off cuts the long line at the right edge of its single row instead.
    app.keys([" w"]).await;
    let screen = app.screen();
    assert!(
        screen.line_with("xxxxxxxx").is_some_and(|line| line.contains("xxx…")),
        "the long line is cut at the edge:\n{screen}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_above_the_diff_limit_shows_only_its_size() {
    let repo = one_file("f", "0123456789\n");
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let app = TestApp::launch_with(Options {
        limits: SizeLimits {
            diff: 4,
            ..SizeLimits::default()
        },
        ..TestApp::options(repo.root(), state_dir.path())
    })
    .await;

    let shape = app
        .shown_file("f")
        .expect("f is listed")
        .diff
        .shape()
        .expect("f is diffed");
    assert_matches!(
        shape.body,
        ShapeBody::Whole {
            reason: WholeReason::TooLarge,
            old_size: None,
            new_size: Some(11),
            ..
        }
    );
    assert!(app.diff_rows().is_empty());
}

/// A file above the word diff's limit shows whole lines, so its header names the line mode and no other, even for a
/// file without a grammar, whose header otherwise names the word mode that the semantic mode falls back to.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_above_the_word_diff_limit_names_only_the_line_mode() {
    let repo = one_file("notes.xyz", "a note\n");
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = TestApp::launch_with(Options {
        limits: SizeLimits {
            word_diff: 4,
            ..SizeLimits::default()
        },
        ..TestApp::options(repo.root(), state_dir.path())
    })
    .await;

    app.keys(["lj"]).await;

    let notes = app.diff_pane().header().notes;
    assert!(
        notes.iter().any(|note| note == "line mode: larger than 4 B")
            && notes.iter().all(|note| !note.contains("word mode")),
        "{notes:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_merge_commit_shows_its_diff_against_its_merged_parents() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[("shared", Some("1\n"))]);
    repo.set_trunk(&trunk);
    let left = repo.commit(&[&trunk], "left", &[("left", Some("from the left\n"))]);
    let right = repo.commit(&[&trunk], "right", &[("right", Some("from the right\n"))]);
    let merge = repo.commit(&[&left, &right], "merge", &[("shared", Some("2\n"))]);
    repo.edit(&merge);

    let mut app = TestApp::launch(repo.root()).await;
    // The merge, the newest commit, shows only the file that it changes against the merge of its parents.
    app.keys(["zg<esc>"]).await;
    assert_eq!(
        app.head_path().commit.as_ref().map(|commit| &commit.id),
        Some(&merge.change_id())
    );
    let titles = app.state().commits().iter().map(CommitModel::title).collect_vec();
    assert!(
        titles.contains(&"merge") && titles.contains(&"left") && titles.contains(&"right"),
        "both parents are in the stack: {titles:?}"
    );
    assert!(app.diff_shows_file("shared"));
    assert!(!app.diff_shows_file("left") && !app.diff_shows_file("right"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_semantic_mode_highlights_only_the_tokens_that_a_reformat_changed() {
    let repo = rust_change(
        "fn add(a: u32, b: u32) -> u32 { a + b }\n",
        indoc! {"
            fn add(
                a: u32,
                b: u32,
            ) -> u64 {
                a + b
            }
        "},
    );
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["ljj"]).await;

    let is_highlighted = |app: &TestApp, snippet: &str| {
        let line = app
            .diff_pane()
            .visible()
            .find_map(|(_, line)| match line.item {
                DiffItem::Rows {
                    sides: RowSides::Inline(side),
                    ..
                } => match side.line {
                    SideLine::Text(text) if text.text.contains(snippet) => Some(text),
                    _ => None,
                },
                DiffItem::Rows {
                    sides: RowSides::Split { old, new },
                    ..
                } => [old, new].into_iter().find_map(|side| match side.line {
                    SideLine::Text(text) if text.text.contains(snippet) => Some(text),
                    _ => None,
                }),
                _ => None,
            })
            .expect("the diff shows the line");
        let start = line.text.find(snippet).expect("the line has the snippet");
        let range = start..start + snippet.len();

        match line.changed {
            RowHighlight::WholeLine => true,
            RowHighlight::Ranges(ranges) => ranges
                .iter()
                .any(|changed| changed.start <= range.start && changed.end >= range.end),
        }
    };
    assert!(is_highlighted(&app, "u64"));
    assert!(!is_highlighted(&app, "a + b"));
    assert!(!is_highlighted(&app, "b: u32,"));

    // The word mode highlights the lines that the reformat split.
    app.keys(["l d"]).await;
    assert!(is_highlighted(&app, "b: u32,"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_renamed_file_shows_both_paths_and_the_diff_between_its_versions() {
    let renamed = ten_lines("old").replace("line 5 of old", "line 5, changed");
    let repo = renaming(&[("old", None), ("new", Some(&renamed))]);
    let mut app = TestApp::launch(repo.root()).await;

    app.keys(["lj"]).await;

    let header = app.diff_pane().header();
    assert_matches!(
        header.shown,
        Shown::File(file) if file.path.as_ref() == "new" && file.copied_from.map(AsRef::as_ref) == Some("old")
    );
    assert!(header.notes.iter().any(|note| note == "renamed"), "{header:?}");
    let texts = app.diff_rows();
    assert!(
        texts
            .iter()
            .any(|line| matches!(line.kind, RowKind::Removed { .. }) && line.text == "line 5 of old")
    );
    assert!(
        texts
            .iter()
            .any(|line| matches!(line.kind, RowKind::Added { .. }) && line.text == "line 5, changed")
    );
    assert!(
        !texts
            .iter()
            .any(|line| matches!(line.kind, RowKind::Added { .. }) && line.text == "line 4 of old"),
        "only the changed line differs"
    );
    // The commit's file list names the file by its new path.
    assert!(app.shown_file("new").is_some() && app.shown_file("old").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_shows_the_diff_of_everything_under_it_and_r_marks_it() {
    let repo = folders();
    let mut app = TestApp::launch(repo.root()).await;

    app.keys(["ljjj"]).await;

    assert_eq!(app.head_path().steps, [PathStep::Folder(RepoPath::new("src/a"))]);
    let added = app
        .diff_rows()
        .into_iter()
        .filter(|line| matches!(line.kind, RowKind::Added { .. }))
        .map(|line| line.text)
        .collect_vec();
    assert!(
        added.contains(&"fn x() {}") && added.contains(&"fn y() {}") && !added.contains(&"fn b() {}"),
        "{added:?}"
    );

    app.keys(["r"]).await;

    assert_eq!(app.review_progress(), Progress::known(2, 5));
    assert_eq!(app.folder_progress("src/a"), Some(Progress::known(2, 2)));
}

#[rstest]
#[case::python("script", "#!/usr/bin/env python3\nprint('hello')\n", "print('hello')")]
#[case::helm(
    "templates/deployment.yaml",
    "name: {{ .Release.Name }}\n",
    "name: {{ .Release.Name }}"
)]
#[tokio::test(flavor = "multi_thread")]
async fn the_text_of_a_deleted_file_determines_its_syntax_language(
    #[case] path: &str,
    #[case] text: &str,
    #[case] expected_line: &str,
) {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[(path, Some(text))]);
    repo.set_trunk(&trunk);
    let delete = repo.commit(&[&trunk], "delete", &[(path, None)]);
    repo.edit(&delete);

    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["lj"]).await;

    let has_syntax = app.diff_pane().visible().any(|(_, line)| match line.item {
        DiffItem::Rows {
            sides: RowSides::Inline(side),
            ..
        } => matches!(
            side.line,
            SideLine::Text(ref row)
                if row.text == expected_line && row.syntax.is_some_and(|spans| !spans.is_empty())
        ),
        _ => false,
    });
    assert!(has_syntax, "deleted file `{path}` should have syntax spans");
}
