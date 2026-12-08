use indoc::indoc;
use jujuba::{ADDED_CHANGE_BACKGROUND, Options, SizeLimits};
use repo_fixture::TestRepo;
use tempfile::TempDir;

use crate::Harness;

use super::support::*;

#[tokio::test(flavor = "multi_thread")]
async fn adversarial_content_shows_escaped_or_summarized() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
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

    let mut app = Harness::launch(repo.root()).await;
    app.resize(260, 40);
    let screen = app.screen();

    assert!(screen.contains("  evil ^[[31mred^@ and <U+202E>reversed"), "{screen}");
    assert!(
        screen.selected_lines().any(|line| line.contains("evil ^[[31m")),
        "the stack pane's row escapes the title too:\n{screen}"
    );
    assert!(screen.contains("Binary · added, 3 B"), "{screen}");
    assert!(
        screen.contains("Binary · added, 5 B"),
        "the Latin-1 file is binary:\n{screen}"
    );
    assert!(screen.contains("+a^Gb    c"), "{screen}");
    assert!(
        screen.line_with("xxxxxxxx").is_some_and(|line| line.contains("xxx…")),
        "the long line is cut at the edge:\n{screen}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_above_the_diff_limit_shows_only_its_size() {
    let repo = one_file("f", "0123456789\n");
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = Harness::launch_with(Options {
        limits: SizeLimits {
            diff: 4,
            ..SizeLimits::default()
        },
        ..Harness::options(repo.root(), state_dir.path())
    })
    .await;
    let screen = app.screen();

    assert!(screen.contains("Too large to diff · added, 11 B"), "{screen}");
    assert!(!screen.contains("0123456789"), "{screen}");
}

/// A file above the word diff's limit shows whole lines, so its header names the line mode and no other, even for a
/// file without a grammar, whose header otherwise names the word mode that the semantic mode falls back to.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_above_the_word_diff_limit_names_only_the_line_mode() {
    let repo = one_file("notes.xyz", "a note\n");
    let state_dir = TempDir::new().expect("the temporary directory can be created");
    let mut app = Harness::launch_with(Options {
        limits: SizeLimits {
            word_diff: 4,
            ..SizeLimits::default()
        },
        ..Harness::options(repo.root(), state_dir.path())
    })
    .await;

    // Wide enough for the header to show every note.
    app.resize(200, 40);
    app.keys("lj").await;

    let screen = app.screen();
    let header = screen.pane("Diff").header;
    assert!(
        header.contains("line mode: larger than 4 B") && !header.contains("word mode"),
        "{screen}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_merge_commit_shows_its_diff_against_its_merged_parents() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("shared", Some("1\n"))]);
    repo.set_trunk(&trunk);
    let left = repo.commit(&[&trunk], "left", &[("left", Some("from the left\n"))]);
    let right = repo.commit(&[&trunk], "right", &[("right", Some("from the right\n"))]);
    let merge = repo.commit(&[&left, &right], "merge", &[("shared", Some("2\n"))]);
    repo.edit(&merge);

    let mut app = Harness::launch(repo.root()).await;
    let screen = app.screen();

    // The merge is the selected commit, and only the file that it changes against the merge of its parents is in it.
    assert!(focused_commit_row(&mut app).contains("merge"), "{screen}");
    assert!(shows_entry(&screen, "shared"), "{screen}");
    assert!(
        !shows_entry(&screen, "left") && !shows_entry(&screen, "right"),
        "{screen}"
    );
    assert!(
        screen.contains("left") && screen.contains("right"),
        "both parents are in the stack:\n{screen}"
    );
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
    let mut app = Harness::launch(repo.root()).await;
    app.keys("ljj").await;
    let screen = app.screen();

    let changed = Some(ADDED_CHANGE_BACKGROUND);
    let background = |app: &mut Harness, text: &str| app.style_of(text).expect("the row shows").bg;
    assert_eq!(background(&mut app, "u64"), changed, "{screen}");
    assert_ne!(background(&mut app, "a + b"), changed, "{screen}");
    assert_ne!(background(&mut app, "b: u32,"), changed, "{screen}");

    // The word mode highlights the lines that the reformat split.
    app.keys("l d").await;
    let screen = app.screen();
    assert_eq!(background(&mut app, "b: u32,"), changed, "{screen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_renamed_file_shows_both_paths_and_the_diff_between_its_versions() {
    let renamed = ten_lines("old").replace("line 5 of old", "line 5, changed");
    let repo = renaming(&[("old", None), ("new", Some(&renamed))]);
    let mut app = Harness::launch(repo.root()).await;

    app.keys("lj").await;
    let screen = app.screen();
    assert!(
        entry_fields(&screen, "old → new").is_some_and(|fields| fields.contains(&"renamed".to_owned())),
        "{screen}"
    );
    assert!(
        screen.contains("-line 5 of old") && screen.contains("+line 5, changed"),
        "{screen}"
    );
    assert!(
        !screen.contains("+line 4 of old"),
        "only the changed line differs:\n{screen}"
    );
    // The files pane names the file by its new path.
    let files = screen.pane("Files").rows;
    assert!(files.iter().any(|row| row.ends_with(" new")), "{screen}");
    assert!(files.iter().all(|row| !row.ends_with(" old")), "{screen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_shows_the_diff_of_everything_under_it_and_r_marks_it() {
    let repo = folders();
    let mut app = Harness::launch(repo.root()).await;
    app.resize(160, 40);

    app.keys("ljjj").await;

    let screen = app.screen();
    assert!(focus_path(&mut app).ends_with("› src/a/"), "{screen}");
    assert!(
        screen.contains("+fn x() {}") && screen.contains("+fn y() {}") && !screen.contains("+fn b() {}"),
        "{screen}"
    );

    app.keys("r").await;

    let screen = app.screen();
    assert!(screen.pane("Stack").header.contains(" 2/5 "), "{screen}");
    assert!(
        screen.line_with(" a/").is_some_and(|line| line.contains("2/2")),
        "{screen}"
    );
}
