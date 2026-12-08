use crossterm::event::KeyCode;
use diff::RowKind;
use itertools::Itertools as _;
use jujuba::{
    Focused, Pane,
    models::{DiffItem, DiffPane, FilesLine, FilesPane, PaneModel, RowState, SelectionModel, Shown, StackLine, StackPane},
};
use rstest::rstest;

use crate::Harness;

use super::support::*;

/// A selection of several commits shows as one revision. The files pane lists only the files that the commits change
/// together, since each description belongs to its own commit. `l` goes into these entries, and `h` back to the
/// commits.
#[tokio::test(flavor = "multi_thread")]
async fn a_selection_of_several_commits_lists_the_files_that_they_change_together() {
    let repo = stack();
    let mut app = Harness::launch(repo.root()).await;

    press(&mut app, "zg\x1bvj").await;

    let files = FilesPane::new(app.app());
    assert_eq!(files.header().shown.map(|shown| shown.count), Some(2));
    let rows = pane_lines(&files)
        .filter_map(|line| match line {
            FilesLine::Folder { path, row, .. } => Some((path.as_ref(), row.progress)),
            FilesLine::File { path, row, .. } => Some((path.as_ref(), row.progress)),
            FilesLine::Description { .. } => Some(("description", None)),
            FilesLine::Separator | FilesLine::Comment { .. } => None,
        })
        .collect_vec();
    assert_eq!(
        rows,
        [
            ("src", Some(progress(0, 2))),
            ("src/c.rs", Some(progress(0, 1))),
            ("src/lib.rs", Some(progress(0, 1))),
        ]
    );
    // The files of the selection are those that the commits change together, from the trunk to the newest commit.
    let added = diff_texts(app.app())
        .into_iter()
        .filter(|line| matches!(line.kind, RowKind::Added { .. }))
        .map(|line| line.text)
        .collect_vec();
    assert!(added.contains(&"fn c() {}") && added.contains(&"fn b() {}"), "{added:?}");

    app.keys("l").await;
    assert_eq!(head_after_commit(app.app()), [Step::File("src/c.rs")]);
    app.keys("h").await;
    assert_eq!(SelectionModel::new(app.app()).focused, Focused::Pane(Pane::Stack));
    assert_ne!(DiffPane::new(app.app()).header().shown, Shown::Nothing);
}

/// `%` in the stack pane, `%` in the files pane and `l` show the whole stack in the diff pane: the hunks of every file,
/// without the descriptions, which belong to their own commits, and `j` goes through them from one file to the next.
/// The keys wait for the files of the range when they come before the files load.
#[tokio::test(flavor = "multi_thread")]
async fn percent_in_the_stack_and_the_files_pane_then_l_reads_the_whole_stack() {
    let (repo, _) = three_commits();
    let mut app = Harness::launch(repo.root()).await;

    app.keys("%l%l").await;
    assert_eq!(
        FilesPane::new(app.app()).header().shown.map(|shown| shown.count),
        Some(3)
    );
    assert!(["m", "n", "o"].iter().all(|file| diff_shows_file(app.app(), file)));
    let diff = DiffPane::new(app.app());
    assert_eq!(diff.header().shown, Shown::Files(3));
    assert!(
        !pane_lines(&diff).any(|line| matches!(
            line.item,
            DiffItem::DescriptionHeader { .. }
                | DiffItem::DescriptionLine { .. }
                | DiffItem::DescriptionPlaceholder { .. }
        ))
    );

    // The hunks of `m`, `n` and `o`.
    assert_eq!(head_after_commit(app.app()), [Step::File("m"), Step::Hunk(0, 1)]);
    app.keys("jj").await;
    assert_eq!(head_after_commit(app.app()), [Step::File("o"), Step::Hunk(0, 1)]);
}

/// `r` on every file of a range of several commits marks the files in each commit and leaves the descriptions, which
/// the range doesn't show, to the commits, where `r` in the stack pane marks them with the rest of each commit.
#[tokio::test(flavor = "multi_thread")]
async fn r_on_the_files_of_a_range_leaves_the_descriptions_to_their_commits() {
    let (repo, _) = three_commits();
    let mut app = Harness::launch(repo.root()).await;

    app.keys("%l%r").await;
    assert_eq!(app.app().review_progress(), progress(3, 6));

    app.keys("h").await;
    app.key(KeyCode::Esc).await;
    press(&mut app, "zg\x1br").await;
    assert_eq!(app.app().review_progress(), progress(4, 6));
}

/// `r` on a file of the combined diff marks it in every selected commit that changes it.
#[tokio::test(flavor = "multi_thread")]
async fn r_on_a_file_of_the_combined_diff_marks_it_in_every_commit() {
    let repo = added_then_removed();
    let mut app = Harness::launch(repo.root()).await;
    assert_eq!(app.app().review_progress(), progress(0, 5));

    press(&mut app, "zg\x1bvj").await;
    app.key(KeyCode::Esc).await;
    app.keys("lr").await;

    // The two hunks of the older commit and the one of the newer commit.
    assert_eq!(app.app().review_progress(), progress(3, 5));
    assert_eq!(commit_progress(app.app(), "first"), Some(progress(2, 3)));
    assert_eq!(commit_progress(app.app(), "second"), Some(progress(1, 2)));
}

/// A selection of commits is the commits between two ends, named by their changes, so it follows what the agent does to
/// the stack: a commit that the agent inserts between the ends joins the range, an end that the agent abandons steps
/// inward to the nearest commit that is left, and a single commit that the agent abandons is replaced by its child.
#[rstest]
#[case::an_inserted_commit_joins_the_range("zg\x1bvj", "insert", Some(3), None)]
#[case::an_abandoned_end_steps_inward("zg\x1bvj", "abandon the middle", Some(1), Some("newest"))]
#[case::a_single_abandoned_commit_gives_way_to_its_child("zg\x1bj", "abandon the middle", Some(1), Some("newest"))]
#[tokio::test(flavor = "multi_thread")]
async fn a_selection_of_commits_follows_the_agent_s_rewrites(
    #[case] keys: &str,
    #[case] rewrite: &str,
    #[case] count: Option<usize>,
    #[case] selected_title: Option<&str>,
) {
    let (mut repo, _) = three_commits();
    let (middle, newest) = (repo.find("middle"), repo.find("newest"));
    let mut app = Harness::launch(repo.root()).await;
    press(&mut app, keys).await;

    match rewrite {
        "insert" => {
            let inserted = repo.commit(&[&middle], "inserted", &[("i", Some("i\n"))]);
            let newest = repo.rebase(&newest, &inserted);
            repo.edit(&newest);
        }
        _ => repo.abandon(&middle),
    }

    app.wait_until_app(|app| {
        let count_matches = FilesPane::new(app).header().shown.map(|shown| shown.count) == count;
        let title_matches = selected_title.is_none_or(|expected| {
            let stack = StackPane::new(app);
            pane_lines(&stack).any(|line| {
                matches!(
                    line,
                    StackLine::Commit { title, state, .. } if title == expected && state.is_selected
                )
            })
        });
        count_matches && title_matches
    })
    .await;
}

/// In the combined diff of several commits, a hunk holds the commits that changed its lines, and not a commit that
/// changed only other lines of its file: the older commit changed `l2` and the newer one `l18`. `titles` are those of
/// the commit that holds the hunk and of the other commit.
#[rstest]
#[case::older_commit_s_line("ll", 0, ["first", "second"])]
#[case::newer_commit_s_line("llj", 1, ["second", "first"])]
#[tokio::test(flavor = "multi_thread")]
async fn a_hunk_of_the_combined_diff_holds_the_commits_that_changed_its_lines(
    #[case] keys: &str,
    #[case] hunk: usize,
    #[case] titles: [&str; 2],
) {
    let repo = added_then_removed();
    let mut app = Harness::launch(repo.root()).await;
    press(&mut app, "zg\x1bvj").await;
    app.key(KeyCode::Esc).await;

    app.keys(keys).await;

    assert_eq!(head_after_commit(app.app()), [Step::File("f"), Step::Hunk(hunk, 2)]);
    let stack = StackPane::new(app.app());
    let state_of = |expected: &str| {
        pane_lines(&stack).find_map(|line| match line {
            StackLine::Commit { title, state, .. } if title == expected => Some(state),
            _ => None,
        })
    };
    assert_eq!(
        titles.map(state_of),
        [
            Some(RowState {
                is_selected: true,
                holds_position: true,
            }),
            Some(RowState {
                is_selected: true,
                holds_position: false,
            }),
        ]
    );
}
