use std::collections::HashMap;

use jujuba_model::{ChangeId, CommitId, LineNumber, RepoPath, Side, TextPosition};
use jujuba_review::{
    Anchor, Body, ChangeRange, Comment, CommentId, CommentTarget, CommentTargets, TextLevel, TextVersion,
};

use super::commits::file;
use crate::{
    app::{
        TargetId,
        placement::{CommentPlacements, PlacedComments, PlacedTarget},
    },
    commits::{CommitDetails, CommitModel, Revision},
    content::SizeLimits,
};

#[derive(Default)]
struct TestComments {
    revision: Revision,
    revisions: HashMap<ChangeId, Revision>,
    entries: Vec<(Comment, Option<LineNumber>, bool)>,
}

impl TestComments {
    fn insert(&mut self, comment: Comment, line: Option<LineNumber>, outdated: bool) {
        let revision = Revision::next();
        self.revision = revision;

        for change in comment.commits.changes() {
            self.revisions.insert(change.clone(), revision);
        }

        self.entries.push((comment, line, outdated));
    }
}

impl PlacedComments for TestComments {
    fn all_placement_revision(&self) -> Revision {
        self.revision
    }

    fn placement_revision(&self, change: &ChangeId) -> Option<Revision> {
        self.revisions.get(change).copied()
    }

    fn text_comments_within<'a>(
        &'a self,
        changes: &'a [ChangeId],
        _first: usize,
    ) -> impl Iterator<Item = PlacedTarget<'a>> {
        self.entries
            .iter()
            .filter_map(move |(comment, line, outdated)| {
                let offset = changes.iter().position(|change| change == comment.commits.newest())?;

                Some((offset, comment, *line, *outdated))
            })
            .flat_map(|(offset, comment, line, outdated)| {
                comment
                    .targets
                    .iter()
                    .enumerate()
                    .map(move |(index, target)| PlacedTarget {
                        id: TargetId {
                            comment: comment.id,
                            index,
                        },
                        target,
                        line,
                        outdated,
                        range: offset..=offset,
                    })
            })
    }
}

fn make_comment(change: &str, path: &str, side: Side, start: (u32, usize), end: (u32, usize)) -> Comment {
    let range = TextPosition {
        line: LineNumber::new(start.0),
        byte: start.1,
    }..TextPosition {
        line: LineNumber::new(end.0),
        byte: end.1,
    };
    let lines = ["line 1", "line 2", "line 3"];
    let anchor = Anchor::new(
        TextVersion::new(b"v1".as_slice()),
        range,
        lines[(start.0 - 1) as usize..end.0 as usize].iter().copied(),
    )
    .expect("valid anchor");
    Comment {
        id: CommentId::generate(),
        commits: ChangeRange::one(ChangeId::from(change)),
        written_on: CommitId::from("1111111111111111111111111111111111111111"),
        targets: CommentTargets::one(CommentTarget::Text {
            path: RepoPath::new(path),
            side,
            anchor,
            level: TextLevel::Token,
        }),
        body: Body::new("note").expect("valid body"),
        yanked: false,
    }
}

#[test]
fn reorder_with_same_keys_updates_comment_commit_indices() {
    let change_a = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let change_b = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let commit_a = CommitModel::new(
        ChangeId::from(change_a),
        "a\n",
        CommitDetails::default(),
        vec![file("a.rs", b"old\n", b"new\n")],
        SizeLimits::default(),
    );
    let commit_b = CommitModel::new(
        ChangeId::from(change_b),
        "b\n",
        CommitDetails::default(),
        vec![file("b.rs", b"old\n", b"new\n")],
        SizeLimits::default(),
    );

    let mut comments = TestComments::default();
    let comment_a = make_comment(change_a, "a.rs", Side::New, (1, 0), (1, 3));
    let comment_b = make_comment(change_b, "b.rs", Side::New, (1, 0), (1, 3));
    comments.insert(comment_a.clone(), Some(LineNumber::new(1)), false);
    comments.insert(comment_b.clone(), Some(LineNumber::new(1)), false);

    let id_a = TargetId {
        comment: comment_a.id,
        index: 0,
    };
    let id_b = TargetId {
        comment: comment_b.id,
        index: 0,
    };

    let mut commits = vec![commit_a, commit_b];
    let mut placements = CommentPlacements::default();
    assert!(placements.update(&commits, Some(&comments)));
    assert_eq!(placements.slot_of(id_a), Some((0, 0)));
    assert_eq!(placements.slot_of(id_b), Some((1, 0)));

    // Reorder [A, B] -> [B, A] with identical commit and comment revisions.
    commits.swap(0, 1);
    assert!(placements.update(&commits, Some(&comments)));
    assert_eq!(placements.slot_of(id_b), Some((0, 0)));
    assert_eq!(placements.slot_of(id_a), Some((1, 0)));
    assert_eq!(placements.comment(0, 0).id, id_b);
    assert_eq!(placements.comment(1, 0).id, id_a);
}

#[test]
fn commented_bytes_spans_multiline_and_skips_outdated() {
    let change = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let commit = CommitModel::new(
        ChangeId::from(change),
        "a\n",
        CommitDetails::default(),
        vec![file("a.rs", b"line 1\nline 2\nline 3\n", b"line 1\nLINE 2\nline 3\n")],
        SizeLimits::default(),
    );

    let mut comments = TestComments::default();
    let active = make_comment(change, "a.rs", Side::New, (1, 2), (2, 4));
    let outdated = make_comment(change, "a.rs", Side::New, (2, 0), (2, 6));
    comments.insert(active, Some(LineNumber::new(2)), false);
    comments.insert(outdated, Some(LineNumber::new(2)), true);

    let mut placements = CommentPlacements::default();
    placements.update(&[commit], Some(&comments));

    let line1: Vec<_> = placements
        .commented_bytes(0, 1, Side::New, LineNumber::new(1), 6)
        .collect();
    let line2: Vec<_> = placements
        .commented_bytes(0, 1, Side::New, LineNumber::new(2), 6)
        .collect();
    assert_eq!(line1, std::slice::from_ref(&(2..6)));
    assert_eq!(line2, std::slice::from_ref(&(0..4)));
}
