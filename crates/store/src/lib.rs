//! Persists the review in a SQLite database: the marks, the version of each change that the user last reviewed, and the
//! comments.
//!
//! Review rows belong to individual changes or groups of changes (`ChangeGroup` for combined hunk marks, `ChangeRange`
//! for comments) and are written only in response to user actions. The store never prunes rows for commits that left
//! the stack or were abandoned, because jj operations such as `jj undo` or `jj op restore` can restore abandoned
//! commits at any time, bringing those marks and comments back into view.
//!
//! All the workspaces of a repository share one database, so several instances of the app may use it at the same time.
//! The database is in WAL mode, so that reads don't wait for writes. The app keeps the review in memory, and for each
//! change to it queues a write, which the store applies on a task of its own, so the UI never waits for a write.
//!
//! The queries are checked at compile time against the schema, with the query data in `.sqlx/`, so a build needs no
//! database. After changing a query or a migration, regenerate the data by running `cargo sqlx prepare -- --tests` in
//! this crate's directory with `DATABASE_URL` set to a database that `sqlx migrate run` created. Then verify it with
//! `cargo sqlx prepare --check`.

use std::{
    io,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::{Duration, Instant},
};

use itertools::Itertools as _;
use jujuba_model::{ChangeId, CommitId, LineNumber, RepoPath, TextPosition};
use jujuba_review::{
    Anchor, AnchorError, Body, ChangeGroup, ChangeMarks, ChangeRange, CombinedMarks, Comment, CommentId, CommentTarget,
    CommentTargets, DescriptionHash, FileMarks, InvalidCommentId, ReviewedVersion, TextLevel, TextVersion,
};
use serde::Serialize;
use sqlx::{
    Connection, Executor, Sqlite, SqliteConnection, SqlitePool,
    migrate::{MigrateError, Migrator},
    pool::PoolConnection,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions, SqliteSynchronous},
};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
};
use uuid::Uuid;

#[cfg(test)]
mod tests;

/// The database that holds the review of one repository.
///
/// The store applies writes in the order of the calls that queue them, on a task that owns one connection. A read sees
/// the writes whose [`PendingWrite`] finished, and maybe some that are still pending. Another instance of the app
/// writes on its own, so its writes and this instance's can interleave in any order.
#[derive(Debug)]
pub struct Store {
    /// The connections that read.
    pool: SqlitePool,

    writes: mpsc::UnboundedSender<QueuedWrite>,

    /// The task that applies the writes.
    writer: JoinHandle<()>,
}

impl Store {
    /// Opens the database at `path`, creates it and its directory if they don't exist, and migrates its schema to the
    /// current version.
    ///
    /// `busy_timeout_ms` is how many milliseconds a query waits for a lock that another connection holds, such as one
    /// of another instance of the app, before it fails. SQLite takes the timeout in milliseconds as an `i32`, which
    /// holds any `u16`.
    pub async fn open(path: &Path, busy_timeout_ms: u16) -> Result<Self, Error> {
        let busy_timeout = Duration::from_millis(busy_timeout_ms.into());

        if let Some(directory) = path.parent() {
            tokio::fs::create_dir_all(directory)
                .await
                .map_err(|source| Error::CreateDirectory {
                    path: directory.to_owned(),
                    source,
                })?;
        }

        // In WAL mode, `NORMAL` only syncs the log at checkpoints, as SQLite recommends: a power failure can lose the
        // last transactions, but it can't corrupt the database. A connection to a local file can't break, so testing
        // it before each use would only cost a round trip.
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .busy_timeout(busy_timeout)
            .synchronous(SqliteSynchronous::Normal);
        let pool = SqlitePoolOptions::new()
            .test_before_acquire(false)
            .connect_with(options)
            .await
            .map_err(|source| Error::Open {
                path: path.to_owned(),
                source,
            })?;

        // Switching a database to WAL mode needs an exclusive lock, which SQLite doesn't wait for with its busy
        // timeout. So when another instance of the app holds a lock on a new database, this retries for as long as the
        // busy timeout of other queries. The mode persists in the file, so this only waits while the database is new.
        const SQLITE_BUSY: &str = "5";
        let deadline = Instant::now() + busy_timeout;

        loop {
            match pool.execute("PRAGMA journal_mode = WAL").await {
                Err(sqlx::Error::Database(error))
                    if error.code().as_deref() == Some(SQLITE_BUSY) && Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                result => {
                    result?;
                    break;
                }
            }
        }

        // sqlx doesn't lock a SQLite database while it migrates it, so when two instances of the app open a new
        // database at once, both would apply the migrations, and the second would fail. An immediate transaction takes
        // the write lock before the migrator reads which migrations are applied, so the second instance waits for the
        // first, and then finds nothing to apply.
        static MIGRATOR: Migrator = sqlx::migrate!();
        let mut connection = pool.acquire().await?;
        let mut transaction = connection.begin_with("BEGIN IMMEDIATE").await?;
        MIGRATOR.run_direct(None, &mut *transaction, false).await?;
        transaction.commit().await?;

        let (writes, queue) = mpsc::unbounded_channel();

        Ok(Self {
            pool,
            writes,
            writer: tokio::spawn(apply_writes(connection, queue)),
        })
    }

    /// Applies the writes that are still queued, and closes the database.
    pub async fn close(self) {
        drop(self.writes);

        if let Err(error) = self.writer.await
            && error.is_panic()
        {
            std::panic::resume_unwind(error.into_panic());
        }

        self.pool.close().await;
    }

    /// The marks of `changes`, and the versions of them that the user last reviewed, for the app to load into its
    /// [`jujuba_review::Marks`].
    ///
    /// The read may miss the writes that are still queued, so the app must not change the marks of `changes` before it
    /// has loaded them.
    pub async fn marks(&self, changes: impl IntoIterator<Item = &ChangeId>) -> Result<StoredMarks, Error> {
        let changes = json_strings(changes.into_iter().map(AsRef::<str>::as_ref));
        let descriptions = sqlx::query!(
            "SELECT change_id, hash FROM description_marks WHERE change_id IN (SELECT value FROM json_each(?))",
            changes,
        )
        .fetch_all(&self.pool)
        .await?;

        // One row per file rather than per hunk, because sqlx's cost per row is most of the cost of the read.
        let files = sqlx::query!(
            r#"SELECT change_id, path, group_concat(hex(hunk), '') AS "hunks!: String" FROM hunk_marks
            WHERE change_id IN (SELECT value FROM json_each(?)) GROUP BY change_id, path"#,
            changes,
        )
        .fetch_all(&self.pool)
        .await?;

        let versions = sqlx::query!(
            "SELECT change_id, version FROM reviewed_versions WHERE change_id IN (SELECT value FROM json_each(?))",
            changes,
        )
        .fetch_all(&self.pool)
        .await?;

        let descriptions = descriptions.into_iter().map(|row| ChangeMarks {
            change: ChangeId::from(row.change_id),
            description_hash: Some(DescriptionHash::from(decode_u128(&row.hash))),
            files: Vec::new(),
        });
        let files = files.into_iter().map(|row| ChangeMarks {
            change: ChangeId::from(row.change_id),
            description_hash: None,
            files: vec![FileMarks {
                path: RepoPath::new(row.path),
                hunks: decode_hex_hunks(&row.hunks),
            }],
        });

        Ok(StoredMarks {
            marks: descriptions.chain(files).collect(),
            versions: versions
                .into_iter()
                .map(|row| (ChangeId::from(row.change_id), ReviewedVersion::new(row.version)))
                .collect(),
        })
    }

    /// The comments of all changes, in the order in which they were written. They are few, and a comment on changes
    /// that left the stack shows again when they come back, so this reads all of them.
    pub async fn comments(&self) -> Result<Vec<Comment>, Error> {
        let mut transaction = self.pool.begin().await?;
        let comments = sqlx::query_as!(
            CommentRow,
            "SELECT id, change_ids, commit_id, body, yanked FROM comments ORDER BY id"
        )
        .fetch_all(&mut *transaction)
        .await?;
        let targets = sqlx::query_as!(
            CommentTargetRow,
            "SELECT comment_id, target, description_change_id, path, side, version, start_line, \
                start_byte, end_line, end_byte, lines, level \
            FROM comment_targets ORDER BY comment_id, position"
        )
        .fetch_all(&mut *transaction)
        .await?;
        transaction.commit().await?;

        let mut targets_by_comment = std::collections::HashMap::<_, Vec<_>>::new();
        for target in targets {
            let id = CommentId::try_from(Uuid::from_u128(decode_u128(&target.comment_id)))?;
            targets_by_comment.entry(id).or_default().push(target.into_target(id)?);
        }

        comments
            .into_iter()
            .map(|row| {
                let id = CommentId::try_from(Uuid::from_u128(decode_u128(&row.id)))?;
                let changes: Vec<String> = serde_json::from_str(&row.change_ids)
                    .expect("the schema checks that the change IDs are a JSON array");
                let changes = changes.into_iter().map(ChangeId::from).collect_vec();
                let invalid = |source| Error::InvalidComment { id, source };

                Ok(Comment {
                    id,
                    commits: ChangeRange::new(changes).expect("the schema checks that a comment has changes"),
                    written_on: CommitId::from(row.commit_id),
                    body: Body::new(&row.body).ok_or_else(|| invalid(InvalidComment::BlankBody))?,
                    yanked: row.yanked != 0,
                    targets: targets_by_comment
                        .remove(&id)
                        .and_then(CommentTargets::new)
                        .ok_or_else(|| invalid(InvalidComment::NoTargets))?,
                })
            })
            .collect()
    }

    /// The combined hunk marks of all groups of changes. They are grouped by change set and path, and loaded once when
    /// the store opens alongside comments.
    pub async fn combined_marks(&self) -> Result<Vec<CombinedMarks>, Error> {
        let rows = sqlx::query!(
            r#"SELECT change_ids, path, group_concat(hex(hunk), '') AS "hunks!: String" FROM combined_hunk_marks
            GROUP BY change_ids, path ORDER BY change_ids, path"#
        )
        .fetch_all(&self.pool)
        .await?;

        let mut marks: Vec<CombinedMarks> = Vec::new();
        let mut last_change_ids: Option<String> = None;

        for row in rows {
            let file = FileMarks {
                path: RepoPath::new(row.path),
                hunks: decode_hex_hunks(&row.hunks),
            };

            if last_change_ids.as_deref() == Some(row.change_ids.as_str()) {
                marks
                    .last_mut()
                    .expect("previous iteration pushed a group for matching change_ids")
                    .files
                    .push(file);
                continue;
            }

            let changes: Vec<String> =
                serde_json::from_str(&row.change_ids).expect("the schema checks that the change IDs are a JSON array");
            let group = ChangeGroup::new(changes.into_iter().map(ChangeId::from))
                .expect("the schema checks that a combined mark has at least one change");

            last_change_ids = Some(row.change_ids);
            marks.push(CombinedMarks {
                group,
                files: vec![file],
            });
        }

        Ok(marks)
    }

    /// The changes that have marks of their description or of hunks (single or combined), which the app looks for among
    /// the changes that jj rewrote into the stack, as `jj squash` does, because their marks count there.
    pub async fn marked_changes(&self) -> Result<impl ExactSizeIterator<Item = ChangeId> + use<>, Error> {
        let rows = sqlx::query_scalar!(
            r#"SELECT change_id AS "change_id!: String" FROM description_marks
            UNION SELECT change_id FROM hunk_marks
            UNION SELECT value FROM (SELECT DISTINCT change_ids FROM combined_hunk_marks), json_each(change_ids)"#
        )
        .fetch_all(&self.pool)
        .await?;

        Ok(rows.into_iter().map(ChangeId::from))
    }

    /// Queues `write`, which the store applies after the writes queued before it.
    pub fn write(&self, write: Write) -> PendingWrite {
        let (done, result) = oneshot::channel();

        // If the writer stopped, this drops `done`, so the pending write reports it.
        let _ = self.writes.send((write, done));

        PendingWrite(result)
    }
}

/// Why the store failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Failed to create the directory {path}")]
    CreateDirectory {
        path: PathBuf,

        #[source]
        source: io::Error,
    },

    #[error("Failed to open the database {path}")]
    Open {
        path: PathBuf,

        #[source]
        source: sqlx::Error,
    },

    #[error("Failed to migrate the database")]
    Migrate(#[from] MigrateError),

    #[error("A database query failed")]
    Query(#[from] sqlx::Error),

    /// The transaction that held a write failed to start or to commit, so the write didn't take effect. The writes
    /// that shared the transaction get the same error.
    #[error("The transaction of a write failed")]
    Transaction(#[source] Arc<sqlx::Error>),

    #[error("The store stopped applying writes")]
    WriterStopped,

    #[error("The database holds an invalid comment ID")]
    InvalidCommentId(#[from] InvalidCommentId),

    #[error("The database holds an invalid comment {id}")]
    InvalidComment {
        id: CommentId,

        #[source]
        source: InvalidComment,
    },
}

/// What is wrong with a comment in the database, which the schema can't rule out, so another program must have written
/// it.
#[derive(Debug, thiserror::Error)]
pub enum InvalidComment {
    #[error("The comment has no targets")]
    NoTargets,

    #[error("The comment's body is blank")]
    BlankBody,

    #[error("The comment's anchor is invalid")]
    Anchor(#[from] AnchorError),
}

/// The marks that the store holds for some changes.
#[derive(Debug)]
pub struct StoredMarks {
    pub marks: Vec<ChangeMarks>,

    /// The version of each change that the user last reviewed, for the changes that have one.
    pub versions: Vec<(ChangeId, ReviewedVersion)>,
}

/// A change to the database, which [`Store::write`] queues.
#[derive(Debug)]
pub enum Write {
    /// Set `marks` if `set`, and else remove them, as [`jujuba_review::Marks::insert`] and [`jujuba_review::Marks::remove`] do in
    /// memory.
    Marks { marks: Vec<ChangeMarks>, set: bool },

    /// Set combined `marks` if `set`, and else remove them, as [`jujuba_review::Marks::insert_combined`] and
    /// [`jujuba_review::Marks::remove_combined`] do in memory.
    CombinedMarks { marks: Vec<CombinedMarks>, set: bool },

    /// Make `version` the version of `change` that the user last reviewed, or forget that version when `version` is
    /// `None`, as [`jujuba_review::Marks::set_reviewed_version`] does in memory.
    ReviewedVersion {
        change: ChangeId,
        version: Option<ReviewedVersion>,
    },

    /// Insert `comments`, which the user just wrote, or which an undo restores.
    InsertComments(Vec<Comment>),

    /// Give the comment `id` a new body. It changes only the body, so that it doesn't undo a change of the yanked flag in
    /// another instance of the app, and it leaves a deleted comment deleted.
    EditComment { id: CommentId, body: Body },

    /// Mark the stored comments in `ids` as yanked or open.
    SetCommentsYanked { ids: Vec<CommentId>, yanked: bool },

    /// Delete the comments `ids`. IDs of comments that aren't stored are ignored.
    DeleteComments(Vec<CommentId>),
}

impl Write {
    /// Applies the write in a transaction of its own.
    async fn apply_alone(&self, connection: &mut SqliteConnection) -> Result<(), Error> {
        let transaction_error = |error| Error::Transaction(Arc::new(error));

        let mut transaction = connection
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(transaction_error)?;
        self.apply(&mut transaction).await?;

        transaction.commit().await.map_err(transaction_error)
    }

    async fn apply(&self, connection: &mut SqliteConnection) -> Result<(), sqlx::Error> {
        match self {
            Self::Marks { marks, set } => {
                for change in marks {
                    let change_id: &str = change.change.as_ref();

                    if let Some(hash) = change.description_hash {
                        let hash = u128::from(hash).to_be_bytes();
                        let hash = hash.as_slice();

                        if *set {
                            sqlx::query!(
                                "INSERT OR IGNORE INTO description_marks (change_id, hash) VALUES (?, ?)",
                                change_id,
                                hash,
                            )
                            .execute(&mut *connection)
                            .await?;
                        } else {
                            sqlx::query!(
                                "DELETE FROM description_marks WHERE change_id = ? AND hash = ?",
                                change_id,
                                hash,
                            )
                            .execute(&mut *connection)
                            .await?;
                        }
                    }

                    // One statement per file, with the hunks as a JSON array of their hexadecimal forms.
                    for file in &change.files {
                        let path: &str = file.path.as_ref();
                        let hunks = json_strings(file.hunks.iter().map(|&hunk| format!("{hunk:032x}")));

                        if *set {
                            sqlx::query!(
                                "INSERT OR IGNORE INTO hunk_marks (change_id, path, hunk) \
                                SELECT ?1, ?2, unhex(value) FROM json_each(?3)",
                                change_id,
                                path,
                                hunks,
                            )
                            .execute(&mut *connection)
                            .await?;
                        } else {
                            sqlx::query!(
                                "DELETE FROM hunk_marks WHERE change_id = ?1 AND path = ?2 \
                                AND hunk IN (SELECT unhex(value) FROM json_each(?3))",
                                change_id,
                                path,
                                hunks,
                            )
                            .execute(&mut *connection)
                            .await?;
                        }
                    }
                }
            }
            Self::CombinedMarks { marks, set } => {
                for group_marks in marks {
                    let change_ids = json_strings(group_marks.group.changes().iter().map(AsRef::<str>::as_ref));

                    for file in &group_marks.files {
                        let path: &str = file.path.as_ref();
                        let hunks = json_strings(file.hunks.iter().map(|&hunk| format!("{hunk:032x}")));

                        if *set {
                            sqlx::query!(
                                "INSERT OR IGNORE INTO combined_hunk_marks (change_ids, path, hunk) \
                                SELECT ?1, ?2, unhex(value) FROM json_each(?3)",
                                change_ids,
                                path,
                                hunks,
                            )
                            .execute(&mut *connection)
                            .await?;
                        } else {
                            sqlx::query!(
                                "DELETE FROM combined_hunk_marks WHERE change_ids = ?1 AND path = ?2 \
                                AND hunk IN (SELECT unhex(value) FROM json_each(?3))",
                                change_ids,
                                path,
                                hunks,
                            )
                            .execute(&mut *connection)
                            .await?;
                        }
                    }
                }
            }
            Self::ReviewedVersion { change, version } => {
                let change_id: &str = change.as_ref();

                match version {
                    Some(version) => {
                        let version: &[u8] = version.as_ref();
                        sqlx::query!(
                            "INSERT INTO reviewed_versions (change_id, version) VALUES (?, ?) \
                            ON CONFLICT (change_id) DO UPDATE SET version = excluded.version",
                            change_id,
                            version,
                        )
                        .execute(&mut *connection)
                        .await?;
                    }
                    None => {
                        sqlx::query!("DELETE FROM reviewed_versions WHERE change_id = ?", change_id)
                            .execute(&mut *connection)
                            .await?;
                    }
                }
            }
            Self::InsertComments(comments) => {
                for comment in comments {
                    let id = Uuid::from(comment.id).into_bytes();
                    let id = id.as_slice();
                    let changes = json_strings(comment.commits.changes().iter().map(AsRef::<str>::as_ref));
                    let commit: &str = comment.written_on.as_ref();
                    let body: &str = comment.body.as_ref();
                    let yanked = i64::from(comment.yanked);
                    sqlx::query!(
                        "INSERT INTO comments (id, change_ids, commit_id, body, yanked) VALUES (?, ?, ?, ?, ?)",
                        id,
                        changes,
                        commit,
                        body,
                        yanked,
                    )
                    .execute(&mut *connection)
                    .await?;

                    for (position, target) in comment.targets.iter().enumerate() {
                        let position = i64::try_from(position).expect("the target index fits in an `i64`");
                        let path = match target {
                            CommentTarget::File { path }
                            | CommentTarget::Text { path, .. }
                            | CommentTarget::Directory(path) => Some(AsRef::<str>::as_ref(path)),
                            CommentTarget::Commits | CommentTarget::Description { .. } => None,
                        };

                        let (target, description_change, side, anchor) = match target {
                            CommentTarget::Commits => ("commits", None, None, None),
                            CommentTarget::Description { change, anchor, level } => (
                                "description",
                                Some(AsRef::<str>::as_ref(change)),
                                None,
                                Some((anchor, level)),
                            ),
                            CommentTarget::Directory(_) => ("directory", None, None, None),
                            CommentTarget::File { .. } => ("file", None, None, None),
                            CommentTarget::Text {
                                side, anchor, level, ..
                            } => ("text", None, Some(<&str>::from(side)), Some((anchor, level))),
                        };
                        let level = anchor.map(|(_, &level)| <&str>::from(level));
                        let anchor = anchor.map(|(anchor, _)| AnchorColumns::of(anchor));
                        let anchor = anchor.as_ref();
                        sqlx::query!(
                            "INSERT INTO comment_targets (comment_id, position, target, description_change_id, path, side, \
                                version, start_line, start_byte, end_line, end_byte, lines, level) \
                            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                            id,
                            position,
                            target,
                            description_change,
                            path,
                            side,
                            anchor.map(|anchor| anchor.version),
                            anchor.map(|anchor| anchor.start_line),
                            anchor.map(|anchor| anchor.start_byte),
                            anchor.map(|anchor| anchor.end_line),
                            anchor.map(|anchor| anchor.end_byte),
                            anchor.map(|anchor| anchor.lines),
                            level,
                        )
                        .execute(&mut *connection)
                        .await?;
                    }
                }
            }
            Self::EditComment { id, body } => {
                let id = Uuid::from(*id).into_bytes();
                let id = id.as_slice();
                let body: &str = body.as_ref();
                sqlx::query!("UPDATE comments SET body = ? WHERE id = ?", body, id)
                    .execute(&mut *connection)
                    .await?;
            }
            Self::SetCommentsYanked { ids, yanked } => {
                let ids = json_strings(ids.iter().map(|&id| Uuid::from(id).simple().to_string()));
                let yanked = i64::from(*yanked);
                sqlx::query!(
                    "UPDATE comments SET yanked = ?1 WHERE id IN (SELECT unhex(value) FROM json_each(?2))",
                    yanked,
                    ids,
                )
                .execute(&mut *connection)
                .await?;
            }
            Self::DeleteComments(ids) => {
                let ids = json_strings(ids.iter().map(|&id| Uuid::from(id).simple().to_string()));
                sqlx::query!(
                    "DELETE FROM comments WHERE id IN (SELECT unhex(value) FROM json_each(?))",
                    ids
                )
                .execute(&mut *connection)
                .await?;
            }
        }

        Ok(())
    }
}

/// A write that the store queued. Awaiting it returns the result of the write; dropping it leaves the write queued.
#[must_use = "the write happens anyway, but only awaiting it reports whether it failed"]
#[derive(Debug)]
pub struct PendingWrite(oneshot::Receiver<Result<(), Error>>);

impl Future for PendingWrite {
    type Output = Result<(), Error>;

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.0)
            .poll(context)
            .map(|result| result.unwrap_or(Err(Error::WriterStopped)))
    }
}

/// A write in the queue, with the sender of its result.
type QueuedWrite = (Write, oneshot::Sender<Result<(), Error>>);

/// The values of an anchor's columns in the `comment_targets` table.
struct AnchorColumns<'a> {
    version: &'a [u8],
    start_line: i64,
    start_byte: i64,
    end_line: i64,
    end_byte: i64,
    lines: &'a str,
}

impl<'a> AnchorColumns<'a> {
    fn of(anchor: &'a Anchor) -> Self {
        let range = anchor.range();
        let byte = |byte: usize| i64::try_from(byte).expect("an offset into a line in memory fits in an `i64`");

        Self {
            version: anchor.version().as_ref(),
            start_line: range.start.line.get().into(),
            start_byte: byte(range.start.byte),
            end_line: range.end.line.get().into(),
            end_byte: byte(range.end.byte),
            lines: anchor.lines(),
        }
    }
}

struct CommentRow {
    id: Vec<u8>,
    change_ids: String,
    commit_id: String,
    body: String,
    yanked: i64,
}

struct CommentTargetRow {
    comment_id: Vec<u8>,
    target: String,
    description_change_id: Option<String>,
    path: Option<String>,
    side: Option<String>,
    version: Option<Vec<u8>>,
    start_line: Option<i64>,
    start_byte: Option<i64>,
    end_line: Option<i64>,
    end_byte: Option<i64>,
    lines: Option<String>,
    level: Option<String>,
}

impl CommentTargetRow {
    /// Converts the row into a comment target. The schema's constraints guarantee the shape of the row, so only what they
    /// can't check fails.
    fn into_target(self, id: CommentId) -> Result<CommentTarget, Error> {
        let Self {
            target,
            description_change_id,
            path,
            side,
            version,
            start_line,
            start_byte,
            end_line,
            end_byte,
            lines,
            level,
            ..
        } = self;

        let invalid = |source| Error::InvalidComment { id, source };

        let anchor = || -> Result<(Anchor, TextLevel), Error> {
            let place = |line: Option<i64>, byte: Option<i64>| {
                let line = line.expect("the schema checks that an anchor has line numbers");
                let byte = byte.expect("the schema checks that an anchor has bytes");

                TextPosition {
                    line: LineNumber::from_index(
                        u32::try_from(line - 1).expect("the schema checks that line numbers fit in a `u32`"),
                    ),
                    byte: usize::try_from(byte).expect("the schema checks that bytes aren't negative"),
                }
            };
            let range = place(start_line, start_byte)..place(end_line, end_byte);

            let lines = lines.expect("the schema checks that an anchor has its lines");
            let anchor = Anchor::new(
                TextVersion::new(version.expect("the schema checks that an anchor has a version")),
                range,
                lines.split_terminator('\n'),
            )
            .map_err(|error| invalid(InvalidComment::Anchor(error)))?;
            let level = level
                .expect("the schema checks that an anchor has a level")
                .parse()
                .expect("the schema checks that the level is known");

            Ok((anchor, level))
        };
        let path = || RepoPath::new(path.expect("the schema checks that the target has a path"));

        Ok(match target.as_str() {
            "commits" => CommentTarget::Commits,
            "description" => {
                let (anchor, level) = anchor()?;

                CommentTarget::Description {
                    change: ChangeId::from(
                        description_change_id
                            .expect("the schema checks that a comment on a description names its commit"),
                    ),
                    anchor,
                    level,
                }
            }
            "directory" => CommentTarget::Directory(path()),
            "file" => CommentTarget::File { path: path() },
            "text" => {
                let (anchor, level) = anchor()?;

                CommentTarget::Text {
                    side: side
                        .expect("the schema checks that text has a side")
                        .parse()
                        .expect("the schema checks that the side is known"),
                    anchor,
                    path: path(),
                    level,
                }
            }
            target => unreachable!("the schema checks that the target `{target}` is known"),
        })
    }
}

/// Applies the writes from `queue` in order, until every sender is gone.
///
/// The writes that were queued while the writer was busy share one transaction, because a burst of writes, such as the
/// marks of several hunks that the user marks in quick succession, then costs one commit, which is most of the
/// cost of a small write.
async fn apply_writes(mut connection: PoolConnection<Sqlite>, mut queue: mpsc::UnboundedReceiver<QueuedWrite>) {
    let mut batch = Vec::new();
    while queue.recv_many(&mut batch, usize::MAX).await > 0 {
        let (writes, senders): (Vec<_>, Vec<_>) = batch.drain(..).unzip();

        let results = match apply_together(&mut connection, &writes).await {
            Ok(true) => writes.iter().map(|_| Ok(())).collect(),

            // A failed write may have made SQLite roll back the whole transaction, for example after an I/O error, so
            // none of the batch took effect. Each write is then applied again on its own, which tells each caller what
            // became of its write.
            Ok(false) => {
                let mut results = Vec::with_capacity(writes.len());
                for write in &writes {
                    results.push(write.apply_alone(&mut connection).await);
                }

                results
            }

            Err(error) => {
                let error = Arc::new(error);

                writes
                    .iter()
                    .map(|_| Err(Error::Transaction(Arc::clone(&error))))
                    .collect()
            }
        };

        // A caller that dropped its pending write doesn't wait for the result, so a failed send needs no handling.
        for (sender, result) in senders.into_iter().zip(results) {
            let _ = sender.send(result);
        }
    }
}

/// Applies `writes` in one transaction. Returns `false` if one of them failed, in which case none of them took effect,
/// or the error of the transaction itself.
async fn apply_together(connection: &mut SqliteConnection, writes: &[Write]) -> Result<bool, sqlx::Error> {
    let mut transaction = connection.begin_with("BEGIN IMMEDIATE").await?;
    for write in writes {
        if write.apply(&mut transaction).await.is_err() {
            transaction.rollback().await?;
            return Ok(false);
        }
    }

    transaction.commit().await?;

    Ok(true)
}

/// Decodes concatenated 32-character hexadecimal hunk IDs returned by SQLite's `group_concat(hex(hunk), '')`.
fn decode_hex_hunks(hunks: &str) -> Vec<u128> {
    hunks
        .as_bytes()
        .chunks(32)
        .map(|hex| {
            let hex = str::from_utf8(hex).expect("`hex` returns ASCII");
            u128::from_str_radix(hex, 16).expect("`hex` returns hexadecimal digits")
        })
        .collect()
}

/// Decodes a hunk ID, a description hash or a comment ID, which the schema checks to be 16 bytes long.
fn decode_u128(bytes: &[u8]) -> u128 {
    u128::from_be_bytes(
        bytes
            .try_into()
            .expect("the schema checks that the value is 16 bytes long"),
    )
}

/// The JSON array of `values`, for SQLite's `json_each`, which turns it back into a table of values, so that one
/// statement can take a list of values.
fn json_strings(values: impl IntoIterator<Item = impl Serialize>) -> String {
    serde_json::to_string(&values.into_iter().collect_vec()).expect("a list of strings converts to JSON")
}
