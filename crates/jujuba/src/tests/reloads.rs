use std::{
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

use crossterm::event::KeyCode;
use indoc::formatdoc;
use itertools::Itertools as _;
use crate::Event;
use ratatui::style::{Color, Style};
use repo_fixture::TestRepo;
use rstest::rstest;

use super::TestApp;

use super::support::*;

#[tokio::test(flavor = "multi_thread")]
async fn the_trunk_moves_past_the_selected_commit_while_the_agent_writes() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[]);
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

    // The oldest of the six commits.
    app.keys(["jjjjj"]).await;
    let screen = app.screen();
    assert!(shows_entry(&screen, "file1.rs"), "{screen}");

    // The agent writes a file, and the trunk moves up to the fourth commit, as after a merge of the older commits.
    repo.write("new.rs", "fn new() {}\n");
    repo.set_trunk(&commits[4]);
    let screen = app
        .wait_until(|screen| screen.pane("Stack").header.contains(" 0/5 "))
        .await;

    assert!(screen.contains("commit 6"), "{screen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_large_file_that_the_agent_rewrites_keeps_drawing() {
    // A Rust file of about 600 KB, below the limit of the syntax, whose diff takes longer than a frame.
    let base: String = (0..20_000)
        .map(|number| format!("fn function_{number}() {{ let x = {number}; }}\n"))
        .collect();
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("big.rs", Some(&base))]);
    repo.set_trunk(&trunk);
    let commit = repo.commit(
        &[&trunk],
        "change one line",
        &[("big.rs", Some(&base.replace("let x = 3;", "let y = 3;")))],
    );
    repo.edit(&commit);
    let mut app = TestApp::launch(repo.root()).await;
    let screen = app.screen();
    assert!(screen.contains("let y = 3;"), "{screen}");

    // The agent adds thirty lines at the top, so the new diff has more rows than the one that shows.
    let added: String = (0..30).map(|number| format!("fn added_{number}() {{}}\n")).collect();
    repo.write(
        "big.rs",
        &format!("{added}{}", base.replace("let x = 3;", "let y = 3;")),
    );
    let screen = app.wait_for("fn added_0").await;
    app.settle().await;
    let screen_after = app.screen();

    assert!(screen_after.contains("fn added_0"), "{screen}\n{screen_after}");
    assert!(!screen_after.contains("semantic diff failed"), "{screen_after}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_rows_have_the_syntax_colours_of_their_text_after_the_agent_rewrites_a_file() {
    let trunk_text = functions(0, 6);
    let repo = rust_change(&trunk_text, &functions(0, 8));
    let mut app = TestApp::launch(repo.root()).await;
    // The commit, its description, then the file.
    app.keys(["lj"]).await;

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
        wait_for_highlighted(&mut app, marker).await;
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

/// Waits until the screen shows `text` and the workers have highlighted the rows that the app asked for.
async fn wait_for_highlighted(app: &mut TestApp, text: &str) {
    app.wait_for(text).await;
    app.settle().await;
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
                .and_then(|span| crate::syntax_style(span.kind).fg)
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
    let held = hold_stacks_until(&mut app, |_| true).await;
    key_ahead(&mut app, KeyCode::Char('v'));
    key_ahead(&mut app, KeyCode::Char('k'));
    for event in held {
        app.handle(event);
    }
    key_ahead(&mut app, KeyCode::Char('j'));
    app.settle().await;
    app.key(KeyCode::Esc).await;

    app.keys(["ljj"]).await;
    assert!(focus_path(&mut app).ends_with("› o"), "{}", app.screen());
}

/// Handles the events that arrive, but holds back the stacks, until a stack that `matches` accepts arrives, and returns
/// the held stacks, oldest first, so that the test chooses when the app gets them.
async fn hold_stacks_until(app: &mut TestApp, mut matches: impl FnMut(&repo::Stack) -> bool) -> Vec<Event> {
    hold_events(
        app,
        |event| matches!(event, Event::StackLoaded(_)),
        |event| matches!(event, Event::StackLoaded(loaded) if loaded.as_ref().as_ref().is_ok_and(&mut matches)),
    )
    .await
}

#[rstest]
#[case::lines_added_above(new_lines() + &numbered_lines(1..=120, &CHANGED.collect_vec()), "+ 51 − 41")]
#[case::lines_removed_above(numbered_lines(11..=120, &CHANGED.collect_vec()), "+ 41 − 51")]
#[case::the_hunk_rewritten_above_the_line(
    numbered_lines(1..=120, &CHANGED.collect_vec()).replace("line 58\n", "line 58 rewritten\n"),
    "+ 42 − 42"
)]
#[tokio::test(flavor = "multi_thread")]
async fn a_reload_keeps_the_selected_line_on_its_row(#[case] content: String, #[case] counts: &str) {
    let repo = changed_lines();
    let mut app = TestApp::launch(repo.root()).await;
    select_in_the_middle(&mut app, "+line 80 changed").await;
    // The selected row of the diff pane, whose cells after the borders of the files pane and of the diff pane have
    // the selection's background.
    let selected_row = |app: &mut TestApp| {
        app.cells().iter().position(|row| {
            let start = row.windows(2).rposition(|pair| pair[0].0 == "│" && pair[1].0 == "│");
            start.is_some_and(|start| row[start + 2].1.bg == Some(crate::SELECTION_BACKGROUND))
        })
    };
    let row = selected_row(&mut app);
    assert!(row > Some(5), "zz puts the line in the middle:\n{}", app.screen());

    repo.write("f", &content);
    wait_for_diff_counts(&mut app, counts).await;

    // The selected line keeps its row when lines above it move, and when its hunk is rewritten, which keeps the
    // selection on the line with the same number.
    assert_eq!(selected_row(&mut app), row, "{}", app.screen());
}

/// Ten lines that the agent adds to the start of a file.
fn new_lines() -> String {
    (1..=10).map(|line| format!("new {line}\n")).collect()
}

/// Selects the row of `f` that shows `text`, from the commit, and puts it in the middle of the diff pane.
async fn select_in_the_middle(app: &mut TestApp, text: &str) {
    // The description, `a`, `f`, its hunk and the hunk's first line.
    app.keys(["ljjll"]).await;
    for _ in 0..200 {
        if app.screen().selected_lines().any(|line| line.contains(text)) {
            break;
        }
        app.keys(["j"]).await;
    }
    app.keys(["zz"]).await;
}

/// Waits until the header of the diff pane says `counts`, the changed lines of the commit, after a reload, and until
/// the app is idle.
async fn wait_for_diff_counts(app: &mut TestApp, counts: &str) {
    app.wait_until(|screen| screen.line_with(" Diff · ").is_some_and(|title| title.contains(counts)))
        .await;
    app.settle().await;
}

/// The notice of what a reload turned unreviewed waits until the app knows which changes jj rewrote into the stack.
/// Here the agent describes the reviewed commit and then writes a file, whose stack arrives before the app knows the
/// rewrites of the stack before it, and the notice still counts the description.
#[tokio::test(flavor = "multi_thread")]
async fn the_notice_of_a_rewritten_description_survives_the_next_reload() {
    let mut repo = one_file("a.rs", "fn a() {}\n");
    let reviewed = repo.working_copy();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["su"]).await;
    app.keys(["rr"]).await;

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
    let mut held = hold_events(&mut app, is_rewrites, |event| {
        loaded(event, |commit| commit.metadata.description == "described\n")
    })
    .await;
    repo.write("b.rs", "fn b() {}\n");
    held.extend(
        hold_events(&mut app, is_rewrites, |event| {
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

    let screen = app.screen();
    assert!(screen.contains("1 description changed since your review"), "{screen}");
}
