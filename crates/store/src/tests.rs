use std::{assert_matches, ops::Range, path::Path};

use futures::future::try_join_all;
use itertools::Itertools as _;
use jujuba_model::{ChangeId, CommitId, LineNumber, RepoPath, Side, TextPosition};
use jujuba_review::{
    Anchor, Body, ChangeGroup, ChangeMarks, ChangeRange, CombinedMarks, Comment, CommentId, CommentTarget,
    CommentTargets, DescriptionHash, FileMarks, Marks, ReviewedVersion, TextLevel, TextVersion,
};
use sqlx::{Connection, SqliteConnection};
use tempfile::TempDir;
use uuid::Uuid;

use crate::{Error, Store, Write};

/// The position at `byte` of the line `number`.
fn at(number: u32, byte: usize) -> TextPosition {
    TextPosition {
        line: LineNumber::from_index(number - 1),
        byte,
    }
}

/// The whole lines from `first` to `last`.
fn lines(first: u32, last: u32) -> Range<TextPosition> {
    at(first, 0)..at(last + 1, 0)
}

fn change() -> ChangeId {
    ChangeId::from("kxqzvrmnlpwtsoyukxqzvrmnlpwtsoyu")
}

fn commit_id() -> CommitId {
    CommitId::from("0123456789abcdef0123456789abcdef01234567")
}

fn repo_path(path: &str) -> RepoPath {
    RepoPath::new(path)
}

fn anchor(range: Range<TextPosition>) -> Anchor {
    const TEXT: [&str; 3] = ["fn main() {", "    println!(\"hi\");", "}"];

    let lines = range.start.line.index() as usize..=range.end.line_before().unwrap().index() as usize;

    Anchor::new(TextVersion::new(*b"version 1"), range, TEXT[lines].iter().copied()).unwrap()
}

fn comment(target: CommentTarget, body: &str) -> Comment {
    Comment {
        id: CommentId::generate(),
        commits: ChangeRange::one(change()),
        written_on: commit_id(),
        targets: CommentTargets::one(target),
        body: Body::new(body).unwrap(),
        yanked: false,
    }
}

/// One comment of each kind of target on one commit, with text at each level, and a comment on a file and one on its
/// text on a range of two commits.
fn comments() -> Vec<Comment> {
    vec![
        comment(CommentTarget::Commits, "Split this commit."),
        comment(
            CommentTarget::Description {
                change: change(),
                anchor: anchor(lines(1, 1)),
                level: TextLevel::Entry,
            },
            "Say why.",
        ),
        comment(
            CommentTarget::File {
                path: repo_path("src/main.rs"),
            },
            "Rename this file.",
        ),
        comment(
            CommentTarget::Text {
                path: repo_path("src/main.rs"),
                side: Side::Old,
                anchor: anchor(lines(2, 3)),
                level: TextLevel::Hunk,
            },
            "Why was this removed?",
        ),
        comment(
            CommentTarget::Text {
                path: repo_path("src/main.rs"),
                side: Side::New,
                anchor: anchor(at(2, 4)..at(2, 12)),
                level: TextLevel::Token,
            },
            "Use the logger.",
        ),
        Comment {
            commits: ChangeRange::new([change(), ChangeId::from("vrmnkxqzlpwtsoyuvrmnkxqzlpwtsoyu")]).unwrap(),
            ..comment(
                CommentTarget::File {
                    path: repo_path("src/main.rs"),
                },
                "Split this file.",
            )
        },
        comment(CommentTarget::Directory(repo_path("src")), "Split this module."),
        Comment {
            commits: ChangeRange::new([change(), ChangeId::from("vrmnkxqzlpwtsoyuvrmnkxqzlpwtsoyu")]).unwrap(),
            ..comment(
                CommentTarget::Text {
                    path: repo_path("src/main.rs"),
                    side: Side::New,
                    anchor: anchor(lines(1, 3)),
                    level: TextLevel::Line,
                },
                "Why both commits?",
            )
        },
    ]
}

/// The marks of several hunks of `src/main.rs`.
fn hunk_marks(change: ChangeId, hunks: &[u128]) -> ChangeMarks {
    ChangeMarks {
        change,
        description_hash: None,
        files: vec![FileMarks {
            path: repo_path("src/main.rs"),
            hunks: hunks.to_vec(),
        }],
    }
}

async fn open(path: &Path) -> Result<Store, Error> {
    Store::open(path, 5000).await
}

async fn store_in(directory: &TempDir) -> Result<Store, Error> {
    open(&directory.path().join("review.db")).await
}

/// The marks of `changes` that `store` holds, loaded as the app loads them.
async fn saved_marks(store: &Store, changes: &[ChangeId]) -> Marks {
    let stored = store.marks(changes).await.unwrap();
    let mut marks = Marks::default();
    marks.load(changes.iter().cloned(), stored.marks, stored.versions);

    marks
}

/// Queues the writes of the marks `marks`, and the version `version` of the first change.
fn set_marks(store: &Store, marks: Vec<ChangeMarks>, version: Option<&str>) {
    drop(store.write(Write::Marks { marks, set: true }));

    if let Some(version) = version {
        drop(store.write(Write::ReviewedVersion {
            change: change(),
            version: Some(ReviewedVersion::new(version.as_bytes())),
        }));
    }
}

#[tokio::test]
async fn a_new_database_and_its_directory_are_created_with_the_schema() {
    let directory = TempDir::new().unwrap();

    let store = open(&directory.path().join("state/jujuba/review.db")).await.unwrap();

    assert!(store.marks([&change()]).await.unwrap().marks.is_empty());
    assert!(store.comments().await.unwrap().is_empty());
}

#[tokio::test]
async fn what_is_saved_comes_back_after_reopening() {
    let directory = TempDir::new().unwrap();
    let other = ChangeId::from("vrmnkxqzlpwtsoyuvrmnkxqzlpwtsoyu");
    let mut comments = comments();

    let store = store_in(&directory).await.unwrap();
    let commit = ChangeMarks {
        description_hash: Some(DescriptionHash::of("wip\n")),
        ..hunk_marks(change(), &[1, 2, u128::MAX])
    };
    set_marks(&store, vec![commit, hunk_marks(other.clone(), &[1])], Some("trees"));
    drop(store.write(Write::Marks {
        marks: vec![hunk_marks(change(), &[1])],
        set: false,
    }));
    drop(store.write(Write::InsertComments(comments.clone())));
    comments[0].body = Body::new("Split this commit in two.").unwrap();
    drop(store.write(Write::EditComment {
        id: comments[0].id,
        body: comments[0].body.clone(),
    }));
    comments[2].yanked = true;
    drop(store.write(Write::SetCommentsYanked {
        ids: vec![comments[0].id, comments[2].id],
        yanked: true,
    }));
    drop(store.write(Write::SetCommentsYanked {
        ids: vec![comments[0].id],
        yanked: false,
    }));

    store.close().await;

    let store = store_in(&directory).await.unwrap();

    let saved = saved_marks(&store, &[change()]).await;
    let reviewed = saved.of(&change()).unwrap();
    let path = repo_path("src/main.rs");
    assert_eq!(reviewed.reviewed_version(), Some(&ReviewedVersion::new(*b"trees")));
    assert!(reviewed.is_description_reviewed(DescriptionHash::of("wip\n")));
    assert!(!reviewed.is_hunk_reviewed(&path, 1));
    assert!(reviewed.is_hunk_reviewed(&path, 2));
    assert!(reviewed.is_hunk_reviewed(&path, u128::MAX));
    assert!(
        saved.of(&other).is_none(),
        "only the marks of the given changes are loaded"
    );
    assert_eq!(store.comments().await.unwrap(), comments);
}

#[tokio::test]
async fn deleting_comments_removes_exactly_those() {
    let directory = TempDir::new().unwrap();
    let store = store_in(&directory).await.unwrap();
    let comments = comments();
    drop(store.write(Write::InsertComments(comments.clone())));

    store
        .write(Write::DeleteComments(vec![
            comments[1].id,
            comments[3].id,
            CommentId::generate(),
        ]))
        .await
        .unwrap();

    assert_eq!(
        store.comments().await.unwrap(),
        [
            comments[0].clone(),
            comments[2].clone(),
            comments[4].clone(),
            comments[5].clone(),
            comments[6].clone(),
            comments[7].clone()
        ]
    );
}

/// The app doesn't wait for one write before it queues the next, such as when the user moves through the review
/// quickly.
#[tokio::test]
async fn writes_apply_in_the_order_in_which_they_were_queued() {
    let directory = TempDir::new().unwrap();
    let store = store_in(&directory).await.unwrap();

    let pending = (0..20u8)
        .map(|value| {
            store.write(Write::ReviewedVersion {
                change: change(),
                version: Some(ReviewedVersion::new([value])),
            })
        })
        .collect_vec();
    try_join_all(pending).await.unwrap();

    assert_eq!(
        store.marks([&change()]).await.unwrap().versions,
        [(change(), ReviewedVersion::new([19]))]
    );
}

/// Another instance of the app may delete a comment while this one edits its body.
#[tokio::test]
async fn an_edit_does_not_bring_back_a_deleted_comment() {
    let directory = TempDir::new().unwrap();
    let store = store_in(&directory).await.unwrap();
    let comment = comments().remove(1);
    drop(store.write(Write::InsertComments(vec![comment.clone()])));
    drop(store.write(Write::DeleteComments(vec![comment.id])));

    store
        .write(Write::EditComment {
            id: comment.id,
            body: comment.body,
        })
        .await
        .unwrap();

    assert!(store.comments().await.unwrap().is_empty());
}

/// Two instances of the app may change one comment at once: one sends it to the agent, while the user edits its body in
/// the other.
#[tokio::test]
async fn a_send_and_an_edit_of_one_comment_both_apply() {
    let directory = TempDir::new().unwrap();
    let (first, second) = (store_in(&directory).await.unwrap(), store_in(&directory).await.unwrap());
    let mut comment = comments().remove(1);
    first.write(Write::InsertComments(vec![comment.clone()])).await.unwrap();

    let body = Body::new("Say why, in one sentence.").unwrap();
    first
        .write(Write::SetCommentsYanked {
            ids: vec![comment.id],
            yanked: true,
        })
        .await
        .unwrap();
    second
        .write(Write::EditComment {
            id: comment.id,
            body: body.clone(),
        })
        .await
        .unwrap();

    comment.yanked = true;
    comment.body = body;
    assert_eq!(first.comments().await.unwrap(), [comment]);
}

/// The app looks for the changes with marks among those that jj rewrote into the stack, so a change whose only record
/// is the version that the user reviewed isn't one of them.
#[tokio::test]
async fn the_marked_changes_are_those_with_marks_of_descriptions_or_hunks() {
    let directory = TempDir::new().unwrap();
    let store = store_in(&directory).await.unwrap();
    let (described, versioned) = (
        ChangeId::from("vrmnkxqzlpwtsoyuvrmnkxqzlpwtsoyu"),
        ChangeId::from("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"),
    );
    let description = ChangeMarks {
        change: described.clone(),
        description_hash: Some(DescriptionHash::of("wip\n")),
        files: Vec::new(),
    };
    set_marks(&store, vec![hunk_marks(change(), &[1]), description], None);
    store
        .write(Write::ReviewedVersion {
            change: versioned,
            version: Some(ReviewedVersion::new(*b"trees")),
        })
        .await
        .unwrap();

    let marked = store.marked_changes().await.unwrap().sorted_unstable().collect_vec();

    assert_eq!(marked, [change(), described]);
}

/// The writes that arrive while the writer is busy share a transaction, so a write that fails must not take the others
/// with it. The test runs on one thread, so the writer only starts once all three writes are queued.
#[tokio::test(flavor = "current_thread")]
async fn a_failed_write_does_not_undo_the_others_of_its_batch() {
    let directory = TempDir::new().unwrap();
    let store = store_in(&directory).await.unwrap();
    let comments = comments();
    let insert = |comment: &Comment| store.write(Write::InsertComments(vec![comment.clone()]));
    insert(&comments[0]).await.unwrap();

    let (second, duplicate, third) = (insert(&comments[1]), insert(&comments[0]), insert(&comments[2]));

    second.await.unwrap();
    assert_matches!(duplicate.await, Err(Error::Query(_)));
    third.await.unwrap();
    assert_eq!(store.comments().await.unwrap(), comments[..3]);
}

/// Some errors, such as an I/O error, make SQLite roll back the whole transaction, and the other writes of the batch
/// must not report success for what it rolled back. A trigger that raises `ROLLBACK` stands in for such an error,
/// because the test can't make the disk fail at the right moment. The test runs on one thread, so the writer only
/// starts once all three writes are queued.
#[tokio::test(flavor = "current_thread")]
async fn writes_that_sqlite_rolled_back_with_a_failed_one_are_applied_again() {
    let directory = TempDir::new().unwrap();
    let store = store_in(&directory).await.unwrap();
    sqlx::query(
        "CREATE TRIGGER fail BEFORE INSERT ON comments WHEN NEW.body = 'fail' \
        BEGIN SELECT RAISE(ROLLBACK, 'simulated I/O error'); END",
    )
    .execute(&store.pool)
    .await
    .unwrap();

    let other = ChangeId::from("vrmnkxqzlpwtsoyuvrmnkxqzlpwtsoyu");
    let (first, failing, third) = (
        store.write(Write::ReviewedVersion {
            change: change(),
            version: Some(ReviewedVersion::new(*b"first")),
        }),
        store.write(Write::InsertComments(vec![comment(CommentTarget::Commits, "fail")])),
        store.write(Write::ReviewedVersion {
            change: other.clone(),
            version: Some(ReviewedVersion::new(*b"third")),
        }),
    );

    first.await.unwrap();
    assert_matches!(failing.await, Err(Error::Query(_)));
    third.await.unwrap();
    for (change, version) in [(change(), b"first"), (other, b"third")] {
        assert_eq!(
            store.marks([&change]).await.unwrap().versions,
            [(change, ReviewedVersion::new(*version))]
        );
    }
}

/// When another connection holds the write lock for longer than the busy timeout, the writes fail with the reason, and
/// the store keeps working once the lock is free.
#[tokio::test]
async fn writes_that_cant_start_a_transaction_report_why() {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("review.db");
    let store = Store::open(&path, 50).await.unwrap();
    let mut blocker = SqliteConnection::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let lock = blocker.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let comments = comments();

    let insert = |comment: &Comment| store.write(Write::InsertComments(vec![comment.clone()]));
    let results = futures::join!(insert(&comments[0]), insert(&comments[1]));

    assert_matches!(results.0, Err(Error::Transaction(_)));
    assert_matches!(results.1, Err(Error::Transaction(_)));
    lock.rollback().await.unwrap();
    insert(&comments[2]).await.unwrap();
    assert_eq!(store.comments().await.unwrap(), comments[2..3]);
}

/// All the workspaces of a repository share its database, so several instances of the app can open it and write to it
/// at the same time, even while it is new.
#[tokio::test]
async fn several_instances_can_open_and_write_one_database_at_once() {
    let directory = TempDir::new().unwrap();
    let comments = (0..8)
        .map(|index| comment(CommentTarget::Commits, &format!("Comment {index}")))
        .collect_vec();

    let stores = try_join_all(comments.iter().map(|_| store_in(&directory)))
        .await
        .unwrap();
    try_join_all(
        stores
            .iter()
            .zip(&comments)
            .map(|(store, comment)| store.write(Write::InsertComments(vec![comment.clone()]))),
    )
    .await
    .unwrap();

    for store in &stores {
        assert_eq!(store.comments().await.unwrap(), comments);
    }
}

/// The store keeps hashes, IDs and anchors in this encoding, so it must not change once jujuba is released.
#[tokio::test]
async fn stored_rows_decode_as_they_were_written() {
    let directory = TempDir::new().unwrap();
    let store = store_in(&directory).await.unwrap();

    for statement in [
        "INSERT INTO description_marks VALUES ('kxqzvrmnlpwtsoyukxqzvrmnlpwtsoyu', x'70528e2ef7735b8330d923672300462b')",
        "INSERT INTO hunk_marks VALUES ('kxqzvrmnlpwtsoyukxqzvrmnlpwtsoyu', 'src/a.rs', x'000102030405060708090a0b0c0d0e0f')",
        // A comment without `yanked`, which defaults to an open comment.
        "INSERT INTO comments (id, change_ids, commit_id, body) \
        VALUES (x'019a0000000070008000000000000001', '[\"kxqzvrmnlpwtsoyukxqzvrmnlpwtsoyu\"]', \
            '0123456789abcdef0123456789abcdef01234567', 'Why?')",
        "INSERT INTO comment_targets (comment_id, position, target, path, side, version, start_line, start_byte, \
            end_line, end_byte, lines, level) \
        VALUES (x'019a0000000070008000000000000001', 0, 'text', 'src/a.rs', 'new', x'0a0b', 2, 0, 4, 0, \
            'b' || char(10) || 'c' || char(10), 'line')",
    ] {
        sqlx::query(statement).execute(&store.pool).await.unwrap();
    }

    let marks = saved_marks(&store, &[change()]).await;
    let comments = store.comments().await.unwrap();

    let reviewed = marks.of(&change()).unwrap();
    assert!(reviewed.is_description_reviewed(DescriptionHash::of("wip: fix cursor\n")));
    assert!(reviewed.is_hunk_reviewed(&repo_path("src/a.rs"), 0x0001_0203_0405_0607_0809_0a0b_0c0d_0e0f));
    assert_eq!(
        comments,
        [Comment {
            id: CommentId::try_from(Uuid::from_u128(0x019a_0000_0000_7000_8000_0000_0000_0001)).unwrap(),
            commits: ChangeRange::one(change()),
            written_on: commit_id(),
            targets: CommentTargets::one(CommentTarget::Text {
                path: repo_path("src/a.rs"),
                side: Side::New,
                anchor: Anchor::new(TextVersion::new([0x0a, 0x0b]), lines(2, 3), ["b", "c"]).unwrap(),
                level: TextLevel::Line,
            }),
            body: Body::new("Why?").unwrap(),
            yanked: false,
        }]
    );
}

/// SQLite only checks the length of the ID, so reads also verify that it is a version 7 UUID.
#[tokio::test]
async fn reads_report_invalid_comment_ids() {
    let directory = TempDir::new().unwrap();
    let store = store_in(&directory).await.unwrap();
    let id = 0x019a_0000_0000_4000_8000_0000_0000_0001u128.to_be_bytes();
    let change_id = change();
    let commit_id = commit_id();
    sqlx::query!(
        "INSERT INTO comments (id, change_ids, commit_id, body) \
        VALUES (?, json_array(?), ?, 'Why?')",
        id.as_slice(),
        change_id.as_ref(),
        commit_id.as_ref(),
    )
    .execute(&store.pool)
    .await
    .unwrap();

    sqlx::query!(
        "INSERT INTO comment_targets (comment_id, position, target) VALUES (?, 0, 'commits')",
        id.as_slice()
    )
    .execute(&store.pool)
    .await
    .unwrap();

    assert_matches!(store.comments().await, Err(Error::InvalidCommentId(_)));
}

#[tokio::test]
async fn the_reviewed_version_can_be_forgotten_and_the_marks_stay() {
    let directory = TempDir::new().unwrap();
    let store = store_in(&directory).await.unwrap();
    set_marks(&store, vec![hunk_marks(change(), &[1])], Some("trees"));

    store
        .write(Write::ReviewedVersion {
            change: change(),
            version: None,
        })
        .await
        .unwrap();

    let reviewed = saved_marks(&store, &[change()]).await;
    let reviewed = reviewed.of(&change()).unwrap();
    assert_eq!(reviewed.reviewed_version(), None);
    assert!(
        reviewed.is_hunk_reviewed(&repo_path("src/main.rs"), 1),
        "the marks stay"
    );
}

#[tokio::test]
async fn combined_marks_round_trip_and_appear_in_marked_changes() {
    let directory = TempDir::new().unwrap();
    let other = ChangeId::from("vrmnkxqzlpwtsoyuvrmnkxqzlpwtsoyu");
    let group = ChangeGroup::new([change(), other.clone()]).unwrap();
    let path = repo_path("src/main.rs");

    let store = store_in(&directory).await.unwrap();
    drop(store.write(Write::CombinedMarks {
        marks: vec![CombinedMarks {
            group: group.clone(),
            files: vec![FileMarks {
                path: path.clone(),
                hunks: vec![1, 2, u128::MAX],
            }],
        }],
        set: true,
    }));
    drop(store.write(Write::CombinedMarks {
        marks: vec![CombinedMarks {
            group: group.clone(),
            files: vec![FileMarks {
                path: path.clone(),
                hunks: vec![1],
            }],
        }],
        set: false,
    }));
    store.close().await;

    let store = store_in(&directory).await.unwrap();
    let mut marks = Marks::default();
    marks.load_combined(store.combined_marks().await.unwrap());
    assert!(!marks.is_combined_hunk_reviewed(&group, &path, 1));
    assert!(marks.is_combined_hunk_reviewed(&group, &path, 2));
    assert!(marks.is_combined_hunk_reviewed(&group, &path, u128::MAX));

    let marked: Vec<ChangeId> = store.marked_changes().await.unwrap().sorted().collect();
    assert_eq!(marked, [change(), other].into_iter().sorted().collect_vec());
}
