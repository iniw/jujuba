use std::{
    assert_matches,
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

use crossterm::event::KeyCode;
use indoc::formatdoc;
use itertools::Itertools as _;
use model::RepoPath;
use ratatui::style::{Color, Style};
use repo_fixture::TestRepo;
use review::Progress;
use rstest::rstest;

use super::{TestApp, support::*};
use crate::{
    Event, Info, Notice,
    models::{DiffItem, FilesLine, PaneModel, PathStep, RowSides, SideLine, StackLine},
};

#[tokio::test(flavor = "multi_thread")]
async fn the_trunk_moves_past_the_selected_commit_while_the_agent_writes() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[]);
    repo.set_trunk(&trunk);

    let mut commits = vec![trunk];
    for number in 1..=6 {
        let path = format!("file{number}.rs");
        let parent = commits.last().expect("the trunk is there");
        let commit = repo.commit(
            &[parent],
            &format!("commit {number}"),
            &[(path.as_str(), Some("fn f() {}\n"))],
        );
        commits.push(commit);
    }

    repo.edit(&commits[6]);
    let mut app = TestApp::launch(repo.root()).await;

    // The start selects the oldest of the six commits, where the review starts.
    assert!(
        app.files_pane()
            .lines()
            .any(|line| matches!(line, FilesLine::File { path, .. } if path.as_ref() == "file1.rs"))
    );

    // The agent writes a file, and the trunk moves up to the fourth commit, as after a merge of the older commits.
    repo.write("new.rs", "fn new() {}\n");
    repo.set_trunk(&commits[4]);
    app.wait_until_state(|app| app.review_progress() == Progress::known(0, 5))
        .await;

    assert!(
        app.stack_pane()
            .lines()
            .any(|line| matches!(line, StackLine::Commit { title, .. } if title == "commit 6"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_large_file_that_the_agent_rewrites_keeps_drawing() {
    // A Rust file of about 600 KB, below the limit of the syntax, whose diff takes longer than a frame.
    let base: String = (0..20_000)
        .map(|number| format!("fn function_{number}() {{ let x = {number}; }}\n"))
        .collect();
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[], "trunk", &[("big.rs", Some(&base))]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(
        &[&trunk],
        "change one line",
        &[("big.rs", Some(&base.replace("let x = 3;", "let y = 3;")))],
    );
    repo.edit(&commit);
    let mut app = TestApp::launch(repo.root()).await;
    assert!(app.diff_texts().iter().any(|line| line.text.contains("let y = 3;")));

    // The agent adds thirty lines at the top, so the new diff has more rows than the one that shows.
    let added: String = (0..30).map(|number| format!("fn added_{number}() {{}}\n")).collect();
    repo.write(
        "big.rs",
        &format!("{added}{}", base.replace("let x = 3;", "let y = 3;")),
    );
    app.wait_until_state(|app| app.diff_texts().iter().any(|line| line.text.contains("fn added_0")))
        .await;
    app.settle().await;

    assert!(app.diff_texts().iter().any(|line| line.text.contains("fn added_0")));
    assert!(!matches!(app.notice(), Some(Notice::Error(_))));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_rows_have_the_syntax_colours_of_their_text_after_the_agent_rewrites_a_file() {
    let trunk_text = functions(0, 6);
    let repo = rust_change(&trunk_text, &functions(0, 8));
    let mut app = TestApp::launch(repo.root()).await;
    // Enter the commit's description, then move to the file.
    app.keys(["l", "j"]).await;

    // Lines above the visible rows, then within them, then fewer lines above them.
    let rewrites = [
        ("a comment above", format!("// a comment above\n{}", functions(0, 8))),
        (
            "a comment within",
            format!("{}// a comment within\n{}", functions(0, 3), functions(3, 5)),
        ),
        (
            "a comment after deletions",
            format!("{}// a comment after deletions\n{}", functions(1, 2), functions(3, 6)),
        ),
    ];

    for (marker, content) in &rewrites {
        repo.write("src/lib.rs", content);
        app.wait_until_state(|app| app.diff_texts().iter().any(|line| line.text.contains(marker)))
            .await;
        app.settle().await;
        let misdrawn = misdrawn_rows(&mut app, Some(&trunk_text), content);
        assert!(
            misdrawn.is_empty(),
            "after “{marker}”:\n{}\n{}",
            misdrawn.join("\n"),
            app.screen()
        );
    }
}

/// Rust code of `count` functions from `fn function_{first}`, with the kinds of tokens that jujuba's own code has:
/// keywords, types, strings, and doc comments and macros, which inject other languages.
fn functions(first: usize, count: usize) -> String {
    (first..first + count)
        .map(|index| {
            formatdoc! {r#"
                /// Returns the [`Pane`] · of `effect`.
                pub(crate) fn function_{index}(effect: Effect) -> Pane {{
                    let panes = vec![Pane::new("EVOLUTION → …"), Pane::default()];
                    assert_eq!(format!("{{effect:?}}"), "{index}");
                }}
            "#}
        })
        .collect()
}

/// The rows of the diff pane whose characters don't have the foreground of a parse from scratch of their text, which
/// is the line of `old` or `new` that their gutter numbers. A removed row shows a line of `old`, and a context or added
/// row a line of `new`. Each row is described with the expected and the drawn colours.
fn misdrawn_rows(app: &mut TestApp, old: Option<&str>, new: &str) -> Vec<String> {
    let not_cancelled = AtomicBool::new(false);
    let parse = |text: &str| {
        let deadline = Instant::now() + Duration::from_secs(10);

        syntax::Tree::parse(syntax::Language::Rust, text.into(), deadline, &not_cancelled).expect("the text parses")
    };
    let (old_tree, new_tree) = (old.map(parse), parse(new));

    let (mut misdrawn, mut checked) = (Vec::new(), 0);

    for row in app.cells() {
        let symbols = row.iter().map(|(symbol, _)| symbol.as_str()).collect_vec();
        // The diff pane starts after the border of the files pane and its own.
        let Some(start) = symbols
            .windows(2)
            .rposition(|pair| pair == ["│", "│"])
            .map(|index| index + 2)
        else {
            continue;
        };
        let cells = &row[start..];
        let Some((tree, line, text_start)) =
            (1..6)
                .find_map(|width| gutter_line(cells, width))
                .and_then(|(sign, number, text_start)| {
                    let tree = if sign == "-" { old_tree.as_ref()? } else { &new_tree };

                    Some((tree, number, text_start))
                })
        else {
            continue;
        };
        let text = tree.text();
        let line_start = text.split_inclusive('\n').take(line - 1).map(str::len).sum::<usize>();
        let line_text = text[line_start..].split('\n').next().unwrap_or_default();
        let spans = tree.highlights(line_start..line_start + line_text.len()).collect_vec();
        // Each character of the test's texts takes one cell.
        let expected = line_text.char_indices().map(|(byte, _)| {
            let byte = (line_start + byte) as u32;

            spans
                .iter()
                .find(|span| span.range.contains(&byte))
                .and_then(|span| crate::view::theme::syntax(span.kind).fg)
                .unwrap_or(Color::Reset)
        });
        let drawn = cells[text_start..]
            .iter()
            .take_while(|(symbol, _)| symbol != "│" && symbol != "…")
            .map(|(_, style)| style.fg.unwrap_or(Color::Reset));
        let (expected, drawn): (Vec<_>, Vec<_>) = expected.zip(drawn).unzip();
        checked += 1;

        if expected != drawn {
            misdrawn.push(format!("{line_text}\nexpected {expected:?}\ndrawn    {drawn:?}"));
        }
    }

    assert!(checked >= 3, "the diff pane shows rows of text:\n{}", app.screen());

    misdrawn
}

/// The sign, the line number of its side, and the index of the first text cell of a diff row whose gutter has line
/// numbers of `width` digits, if `cells` start with such a row.
fn gutter_line(cells: &[(String, Style)], width: usize) -> Option<(&str, usize, usize)> {
    let symbol = |index: usize| cells.get(index).map(|(symbol, _)| symbol.as_str());
    let number = |start: usize| -> Option<Option<usize>> {
        let field = (start..start + width).map(symbol).collect::<Option<String>>()?;
        let digits = field.trim_start();
        if digits.is_empty() {
            return Some(None);
        }

        digits
            .bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| digits.parse().ok())
    };
    let (old, new) = (number(0)?, number(width + 1)?);
    if symbol(width)? != " " || symbol(2 * width + 1)? != "┊" {
        return None;
    }

    let sign = symbol(2 * width + 2)?;
    let line = match (sign, old, new) {
        ("-", Some(old), None) => old,
        ("+", None, Some(new)) | (" ", Some(_), Some(new)) => new,
        _ => return None,
    };

    Some((sign, line, 2 * width + 3))
}

/// The app keeps waiting for a listing when another listing is queued after it. After a reload, while the panes show
/// one range of several commits and wait for the files of another range, the user goes back to the first range, whose
/// files then list, and the keys move through them.
#[tokio::test(flavor = "multi_thread")]
async fn the_files_of_a_range_list_after_a_reload_between_two_ranges() {
    let (repo, _) = three_commits();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["%"]).await;

    // The agent writes a file, and the test holds the new stack back while the user shrinks the range to two commits.
    repo.write("w", "w\n");
    let held = app
        .hold_events(
            |event| matches!(event, Event::StackLoaded(_)),
            |event| matches!(event, Event::StackLoaded(loaded) if loaded.is_ok()),
        )
        .await;
    app.key_ahead(KeyCode::Char('v'));
    app.key_ahead(KeyCode::Char('k'));

    for event in held {
        app.handle(event);
    }

    app.key_ahead(KeyCode::Char('j'));
    app.settle().await;

    app.keys([
        // Exit extend mode, enter the files pane, and move to the third file.
        "<esc>", "l", "jj",
    ])
    .await;
    assert_eq!(
        app.selection().head.after_commit(),
        [PathStep::File(RepoPath::new("o"))]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reload_after_a_file_listing_never_uses_the_previous_progress() {
    let repo = stack();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["%"]).await;
    assert_eq!(
        app.diff_pane().header().progress.map(|(_, total)| total),
        Some(Progress::known(0, 2))
    );

    repo.write("first.rs", "fn first() {}\n");
    let listing = |event: &Event| matches!(event, Event::FilesListed { .. });
    let files = app.hold_events(listing, listing).await.pop().unwrap();

    repo.write("second.rs", "fn second() {}\n");
    let reload = |event: &Event| matches!(event, Event::StackLoaded(result) if result.is_ok());
    let stack = app.hold_events(reload, reload).await.pop().unwrap();
    // The event loop can handle a listing and a reload in one batch before drawing.
    assert!(app.session.handle(files).is_empty());
    assert!(app.session.handle(stack).is_empty());
    app.draw();

    app.settle().await;
    assert_eq!(
        app.diff_pane().header().progress.map(|(_, total)| total),
        Some(Progress::known(0, 4))
    );
}

#[rstest]
#[case::lines_added_above(new_lines() + &numbered_lines(1..=120, &CHANGED.collect_vec()), 51, 41)]
#[case::lines_removed_above(numbered_lines(11..=120, &CHANGED.collect_vec()), 41, 51)]
#[case::the_hunk_rewritten_above_the_line(
    numbered_lines(1..=120, &CHANGED.collect_vec()).replace("line 58\n", "line 58 rewritten\n"),
    42,
    42
)]
#[tokio::test(flavor = "multi_thread")]
async fn a_reload_keeps_the_selected_line_on_its_row(
    #[case] content: String,
    #[case] added: u32,
    #[case] removed: u32,
) {
    let repo = changed_lines();
    let mut app = TestApp::launch(repo.root()).await;
    select_in_the_middle(&mut app, "line 80 changed").await;
    // The selected row of the diff pane, whose cells after the borders of the files pane and of the diff pane have
    // the selection's background.
    let selected_row = |app: &mut TestApp| {
        app.cells().iter().position(|row| {
            let start = row.windows(2).rposition(|pair| pair[0].0 == "│" && pair[1].0 == "│");

            start.is_some_and(|start| row[start + 2].1.bg == Some(crate::view::SELECTION_BACKGROUND))
        })
    };
    let row = selected_row(&mut app);
    assert!(row > Some(5), "zz puts the line in the middle:\n{}", app.screen());

    repo.write("f", &content);
    app.wait_until_state(|app| app.diff_pane().header().lines == Some((added, removed)))
        .await;
    app.settle().await;

    // The selected line keeps its row when lines above it move, and when its hunk is rewritten, which keeps the
    // selection on the line with the same number.
    assert_eq!(selected_row(&mut app), row, "{}", app.screen());
}

/// Ten lines that the agent adds to the start of a file.
fn new_lines() -> String {
    (1..=10).map(|line| format!("new {line}\n")).collect()
}

/// Selects the added line of `f` whose text contains `text`, from the commit, and puts it in the middle of the diff
/// pane.
async fn select_in_the_middle(app: &mut TestApp, text: &str) {
    app.keys([
        // Move from the commit through the description and `a` to `f`, then into its first hunk and line.
        "l", "jj", "ll",
    ])
    .await;

    for _ in 0..200 {
        if app.diff_pane().lines().any(|line| {
            matches!(
                line.item,
                DiffItem::Rows {
                    sides: RowSides::Inline(ref side),
                    ..
                } if side.is_selected && matches!(side.line, SideLine::Text(ref row) if row.text.contains(text))
            )
        }) {
            break;
        }

        app.keys(["j"]).await;
    }

    app.keys(["zz"]).await;
}

/// The notice of what a reload turned unreviewed waits until the app knows which changes jj rewrote into the stack.
/// Here the agent describes the reviewed commit and then writes a file, whose stack arrives before the app knows the
/// rewrites of the stack before it, and the notice still counts the description.
#[tokio::test(flavor = "multi_thread")]
async fn the_notice_of_a_rewritten_description_survives_the_next_reload() {
    let mut repo = one_file("a.rs", "fn a() {}\n");
    let reviewed = repo.working_copy();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys([
        // Open the unreviewed list and mark both the description and the hunk reviewed.
        "sr", "rr",
    ])
    .await;

    // The test holds back the rewrites that the app asks for, until the stack with the file arrived.
    let is_rewrites = |event: &Event| matches!(event, Event::RewritesFound { .. });
    let loaded = |event: &Event, matches: fn(&repo::Commit) -> bool| {
        let Event::StackLoaded(loaded) = event else {
            return false;
        };
        loaded
            .as_ref()
            .as_ref()
            .is_ok_and(|stack| stack.commits().iter().any(|commit| matches(commit)))
    };
    repo.describe(&reviewed, "described\n");
    let mut held = app
        .hold_events(is_rewrites, |event| {
            loaded(event, |commit| commit.metadata.description == "described\n")
        })
        .await;
    repo.write("b.rs", "fn b() {}\n");
    held.extend(
        app.hold_events(is_rewrites, |event| {
            loaded(event, |commit| {
                commit.files.iter().any(|file| file.path.as_ref() == "b.rs")
            })
        })
        .await,
    );

    for event in held {
        app.handle(event);
    }

    app.settle().await;

    assert_matches!(
        app.notice(),
        Some(Notice::Info(Info::Unreviewed(count))) if count.descriptions == 1 && count.hunks == 0
    );
}
