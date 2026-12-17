use jujuba_model::{ChangeId, LineNumber, RepoPath, Side};
use jujuba_outline::LineKey;
use rstest::rstest;

use super::*;
use crate::{
    app::selection::CommitStep,
    view::fields::{Field, Row, lay_out},
};

fn commit(id: &str) -> CommitStep {
    CommitStep {
        id: ChangeId::from(id),
        prefix_len: 2,
    }
}

fn render(scope: SelectionScope) -> String {
    let steps = scope_steps(&scope);

    if steps.is_empty() {
        return String::new();
    }

    let spans = lay_out(Row::Statusline, vec![Field::path(steps)], 200);

    spans
        .into_iter()
        .map(|(text, _)| text)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn line(side: Side, number: u32) -> LineKey {
    LineKey {
        side,
        number: LineNumber::new(number),
    }
}

#[rstest]
#[case::empty(SelectionScope::default(), "")]
#[case::one_commit(
    SelectionScope {
        commits: Some(CommitsScope::One(commit("kxqzvrmn"))),
        ..Default::default()
    },
    "kxqz"
)]
#[case::commit_range(
    SelectionScope {
        commits: Some(CommitsScope::Range {
            oldest: commit("aaaabbbb"),
            newest: commit("ccccdddd"),
            count: 3,
        }),
        ..Default::default()
    },
    "aaaa..cccc (3)"
)]
#[case::since_review(
    SelectionScope {
        commits: Some(CommitsScope::One(commit("kxqzvrmn"))),
        version: Some(EvolutionPlace::SinceReview),
        files: Some(EntriesScope::File(RepoPath::new("src/lib.rs"))),
        diff: None,
    },
    "kxqz › since review › src/lib.rs"
)]
#[case::reviewed_version(
    SelectionScope {
        commits: Some(CommitsScope::One(commit("kxqzvrmn"))),
        version: Some(EvolutionPlace::Version {
            number: 2,
            recorded: 3,
            reviewed: true,
        }),
        ..Default::default()
    },
    "kxqz › v2/3 ✓"
)]
#[case::nowhere_version(
    SelectionScope {
        commits: Some(CommitsScope::One(commit("kxqzvrmn"))),
        version: Some(EvolutionPlace::Nowhere { recorded: 4 }),
        ..Default::default()
    },
    "kxqz › –/4"
)]
#[case::folder_strips_matching_prefix(
    SelectionScope {
        commits: Some(CommitsScope::One(commit("kxqzvrmn"))),
        version: None,
        files: Some(EntriesScope::Folder(RepoPath::new("src"))),
        diff: Some(DiffScope::Single {
            entry: EntryScope::File(RepoPath::new("src/a/x.rs")),
            hunks: Some(HunkRange {
                first: 0,
                last: 0,
                count: 2,
            }),
            lines: None,
            tokens: None,
        }),
    },
    "kxqz › src/ › a/x.rs › hunk 1/2"
)]
#[case::folder_does_not_strip_sibling_prefix(
    SelectionScope {
        commits: Some(CommitsScope::One(commit("kxqzvrmn"))),
        version: None,
        files: Some(EntriesScope::Folder(RepoPath::new("src"))),
        diff: Some(DiffScope::Single {
            entry: EntryScope::File(RepoPath::new("src_2/x.rs")),
            hunks: None,
            lines: None,
            tokens: None,
        }),
    },
    "kxqz › src/ › src_2/x.rs"
)]
#[case::hunkless_single_file_omits_duplicate_entry(
    SelectionScope {
        commits: Some(CommitsScope::One(commit("kxqzvrmn"))),
        version: None,
        files: Some(EntriesScope::File(RepoPath::new("pending.rs"))),
        diff: Some(DiffScope::Single {
            entry: EntryScope::File(RepoPath::new("pending.rs")),
            hunks: None,
            lines: None,
            tokens: None,
        }),
    },
    "kxqz › pending.rs"
)]
#[case::description_single_line_and_single_token(
    SelectionScope {
        commits: Some(CommitsScope::One(commit("kxqzvrmn"))),
        version: None,
        files: Some(EntriesScope::Description),
        diff: Some(DiffScope::Single {
            entry: EntryScope::Description,
            hunks: Some(HunkRange {
                first: 0,
                last: 0,
                count: 1,
            }),
            lines: Some(LineRange {
                first: line(Side::New, 3),
                last: line(Side::New, 3),
            }),
            tokens: Some(TokenRange::WithinLine { first: 1, last: 1 }),
        }),
    },
    "kxqz › description › hunk 1/1 › line 3 › token 2"
)]
#[case::file_old_lines_and_tokens_across_lines(
    SelectionScope {
        commits: Some(CommitsScope::One(commit("kxqzvrmn"))),
        version: None,
        files: Some(EntriesScope::File(RepoPath::new("a.rs"))),
        diff: Some(DiffScope::Single {
            entry: EntryScope::File(RepoPath::new("a.rs")),
            hunks: Some(HunkRange {
                first: 0,
                last: 1,
                count: 3,
            }),
            lines: Some(LineRange {
                first: line(Side::Old, 10),
                last: line(Side::Old, 12),
            }),
            tokens: Some(TokenRange::AcrossLines { count: 7 }),
        }),
    },
    "kxqz › a.rs › hunks 1..2/3 › -10..-12 › 7 tokens"
)]
#[case::cross_entry_lines_matching_files_scope(
    SelectionScope {
        commits: Some(CommitsScope::One(commit("kxqzvrmn"))),
        version: None,
        files: Some(EntriesScope::Multiple(EntryCounts {
            has_description: true,
            files: 1,
        })),
        diff: Some(DiffScope::CrossEntry {
            entries: EntryCounts {
                has_description: true,
                files: 1,
            },
            level: CrossEntryLevel::Line,
            count: 5,
        }),
    },
    "kxqz › description + 1 file › 5 lines"
)]
#[case::cross_entry_tokens_subset_of_files_scope(
    SelectionScope {
        commits: Some(CommitsScope::One(commit("kxqzvrmn"))),
        version: None,
        files: Some(EntriesScope::Multiple(EntryCounts {
            has_description: true,
            files: 3,
        })),
        diff: Some(DiffScope::CrossEntry {
            entries: EntryCounts {
                has_description: true,
                files: 1,
            },
            level: CrossEntryLevel::Token,
            count: 9,
        }),
    },
    "kxqz › description + 3 files › description + 1 file · 9 tokens"
)]
fn scope_steps_formats_all_scope_combinations(#[case] scope: SelectionScope, #[case] expected: &str) {
    assert_eq!(render(scope), expected);
}
