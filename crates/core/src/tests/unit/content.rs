use std::assert_matches;

use itertools::Itertools as _;
use jujuba_repo::{Contents, FileKind};
use rstest::rstest;

use crate::content::{ContentId, ContentKind, FileContent, PreparedDiff, ShapeBody, SizeLimits, Version, WholeReason};

const FILE: FileKind = FileKind::File { executable: false };

/// The content `bytes`, as a worker reads it within `limits`, with the content ID of a file whose jj ID is `bytes`.
pub(crate) fn content_of(bytes: &[u8], limits: SizeLimits) -> FileContent {
    // The `jujuba-repo` crate stores the version of a file that isn't executable as the first variant of an enum, with the
    // file's ID, which postcard writes as this tuple.
    let stored = postcard::to_allocvec(&(0_u32, bytes, false)).expect("the tuple serializes");
    let id = ContentId::from_bytes(stored).expect("the bytes are the content ID of a file");

    FileContent::from_contents(id, Contents::Bytes(bytes.to_vec()), limits)
}

fn content(bytes: &[u8]) -> FileContent {
    content_of(bytes, SizeLimits::default())
}

/// The diff of `old` and `new`, files of the kind `FILE` or `None` where the file doesn't exist, within `limits`.
fn diff(old: Option<&[u8]>, new: Option<&[u8]>, limits: SizeLimits) -> PreparedDiff {
    let (old, new) = (
        old.map(|old| content_of(old, limits)),
        new.map(|new| content_of(new, limits)),
    );
    let version = |content| Version { content, kind: FILE };

    PreparedDiff::new(old.as_ref().map(version), new.as_ref().map(version), limits)
}

#[rstest]
#[case::nul_byte(b"text\0more\n")]
#[case::latin_1(b"caf\xe9\n")]
fn content_with_a_nul_byte_or_invalid_utf8_is_binary(#[case] bytes: &[u8]) {
    assert_matches!(content(bytes).kind, ContentKind::Binary { size } if size == bytes.len());
}

#[rstest]
#[case::binary(Some(&b"a\0"[..]), Some(&b"b\0"[..]), WholeReason::Binary)]
#[case::binary_against_text(Some(&b"a\n"[..]), Some(&b"\xff"[..]), WholeReason::Binary)]
#[case::same_text(Some(&b"a\n"[..]), Some(&b"a\n"[..]), WholeReason::NoTextChange)]
#[case::added_empty(None, Some(&b""[..]), WholeReason::NoTextChange)]
fn a_change_without_text_hunks_is_reviewed_as_a_whole(
    #[case] old: Option<&[u8]>,
    #[case] new: Option<&[u8]>,
    #[case] expected: WholeReason,
) {
    let diff = diff(old, new, SizeLimits::default());

    assert_matches!(diff.shape.body, ShapeBody::Whole { reason, .. } if reason == expected);
    assert!(diff.text.is_none());
}

#[test]
fn whole_file_hunks_differ_between_versions_and_kinds() {
    let hunk = |new: &[u8], kind| {
        let (old, new) = (content(b"\0"), content(new));
        let diff = PreparedDiff::new(
            Some(Version {
                content: &old,
                kind: FILE,
            }),
            Some(Version { content: &new, kind }),
            SizeLimits::default(),
        );

        match diff.shape.body {
            ShapeBody::Whole { hunk, .. } => hunk,
            ShapeBody::Text(_) => panic!("a binary file has no text hunks"),
        }
    };

    assert_eq!(hunk(b"a\0", FILE), hunk(b"a\0", FILE));
    assert_ne!(hunk(b"a\0", FILE), hunk(b"b\0", FILE));
    assert_ne!(hunk(b"a\0", FILE), hunk(b"a\0", FileKind::File { executable: true }));
}

#[test]
fn lines_above_the_token_limit_have_no_tokens() {
    let limits = SizeLimits {
        tokenized_line: 10,
        ..SizeLimits::default()
    };

    let diff = diff(Some(b"a b\n"), Some(b"a c\nan overly long line\n"), limits);

    let ShapeBody::Text(shape) = &diff.shape.body else {
        panic!("a text diff has text hunks");
    };
    assert_eq!(shape.token_counts, [3, 3, 0]);
    assert!(shape.has_long_lines);
}

#[test]
fn files_above_the_word_diff_limit_only_mark_whole_lines() {
    let limits = SizeLimits {
        word_diff: 3,
        ..SizeLimits::default()
    };

    let diff = diff(Some(b"a b\n"), Some(b"a c\n"), limits);

    assert_matches!(&diff.shape.body, ShapeBody::Text(shape) if !shape.has_words);
    assert!(diff.text.is_some_and(|text| text.words.is_none()));
}

#[test]
fn the_shape_has_the_kinds_and_line_numbers_of_the_rows() {
    let diff = diff(Some(b"1\n2\n3\n"), Some(b"1\nzwei\n3\n"), SizeLimits::default());

    let (ShapeBody::Text(shape), Some(text)) = (&diff.shape.body, &diff.text) else {
        panic!("a text diff has text hunks");
    };
    let numbers = |kind: jujuba_diff::RowKind| match kind {
        jujuba_diff::RowKind::Context { old, new } => (Some(old.get()), Some(new.get())),
        jujuba_diff::RowKind::Removed { old } => (Some(old.get()), None),
        jujuba_diff::RowKind::Added { new } => (None, Some(new.get())),
    };

    for (shape_hunk, hunk) in shape.hunks.iter().zip(text.diff.hunks()) {
        assert!(
            shape
                .row_kinds(shape_hunk)
                .map(numbers)
                .eq(hunk.rows().map(|row| numbers(row.kind)))
        );
    }
}

#[test]
fn a_row_ending_with_crlf_says_so_where_its_pair_ends_otherwise() {
    let diff = diff(Some(b"a\nb\r\nc\r\n"), Some(b"a\r\nb\nc\r\n"), SizeLimits::default());

    let (ShapeBody::Text(shape), Some(text)) = (&diff.shape.body, &diff.text) else {
        panic!("a text diff has text hunks");
    };
    let hunk = &shape.hunks[0];
    let rows = text.diff.hunk(0).expect("the diff has a hunk").rows();
    let says_crlf = (0..)
        .zip(rows)
        .filter(|&(row, _)| shape.shows_crlf(hunk, row))
        .map(|(_, row)| (row.kind, row.text))
        .collect_vec();
    // The removed `b` and the added `a` end with CRLF where their pairs don't, and `c` is the same line on both sides.
    assert_matches!(
        says_crlf[..],
        [
            (jujuba_diff::RowKind::Removed { .. }, "b"),
            (jujuba_diff::RowKind::Added { .. }, "a")
        ]
    );
}

#[test]
fn a_diff_weighs_the_texts_that_it_keeps_alive() {
    let old = "a line of the file\n".repeat(10_000);
    let new = format!("{old}one more line\n");

    let diff = diff(Some(old.as_bytes()), Some(new.as_bytes()), SizeLimits::default());

    assert!(diff.weight() >= old.len() + new.len());
}

/// Each hunk of a diff over two commits belongs to the commits that changed its lines, by their indices with the newer
/// commit first. A commit whose change shows in another hunk, or in no hunk because the newer commit undid it, doesn't
/// own the hunk.
#[rstest]
#[case::lines_of_each_commit(&[(2, "X2"), (15, "l15\ntmp")], &[(2, "X2"), (18, "Y18")], vec![vec![1], vec![0]])]
#[case::a_line_that_both_commits_changed(&[(2, "X2")], &[(2, "Z2")], vec![vec![0, 1]])]
#[case::a_change_that_the_newer_commit_undid(&[(10, "l10\ntmp"), (12, "X12")], &[(12, "X12")], vec![vec![1]])]
#[case::lines_that_the_newer_commit_added_to_those_of_the_older(&[(5, "l5\na")], &[(5, "l5\na\nb")], vec![vec![0, 1]])]
fn the_hunks_of_a_diff_over_several_commits_belong_to_the_commits_that_changed_their_lines(
    #[case] older: &[(usize, &str)],
    #[case] newer: &[(usize, &str)],
    #[case] expected: Vec<Vec<usize>>,
) {
    // Twenty lines, `l1` to `l20`, with the replacements `changes` of some lines, such as `(2, "X2")`.
    let lines = |changes: &[(usize, &str)]| {
        (1..=20)
            .map(|line| {
                let text = changes.iter().find(|(changed, _)| *changed == line);

                text.map_or_else(|| format!("l{line}\n"), |(_, text)| format!("{text}\n"))
            })
            .collect::<String>()
    };
    let (base, older, newer) = (lines(&[]), lines(older), lines(newer));
    let diff = |old: &str, new: &str| self::diff(Some(old.as_bytes()), Some(new.as_bytes()), SizeLimits::default());

    let (combined, commits) = (diff(&base, &newer), [diff(&older, &newer), diff(&base, &older)]);
    let hunk_commits = combined
        .shape
        .hunk_commits(&commits.each_ref().map(|diff| &*diff.shape));

    assert_eq!(hunk_commits, expected);
}

#[test]
fn every_commit_owns_the_hunks_when_a_commit_s_diff_has_no_text_hunks() {
    let diff = |old: &[u8], new: &[u8]| diff(Some(old), Some(new), SizeLimits::default());

    let (combined, commits) = (diff(b"a\n", b"b\n"), [diff(b"\0", b"b\n"), diff(b"a\n", b"\0")]);
    let hunk_commits = combined
        .shape
        .hunk_commits(&commits.each_ref().map(|diff| &*diff.shape));

    assert_eq!(hunk_commits, [[0, 1]]);
}

#[test]
fn a_combined_diff_attributes_mode_and_text_changes_separately() {
    let before = content(b"before\n");
    let after = content(b"after\n");
    let old = Version {
        content: &before,
        kind: FILE,
    };
    let executable = FileKind::File { executable: true };
    let middle = Version {
        content: &before,
        kind: executable,
    };
    let new = Version {
        content: &after,
        kind: executable,
    };
    let limits = SizeLimits::default();
    let chmod = PreparedDiff::new(Some(old), Some(middle), limits);
    let edit = PreparedDiff::new(Some(middle), Some(new), limits);
    let combined = PreparedDiff::new(Some(old), Some(new), limits);

    assert_eq!(combined.shape.hunk_commits(&[&edit.shape, &chmod.shape]), [[0], [1]]);
}
