use std::{cmp::Reverse, collections::HashMap};

use derive_more::{AsRef, Display, Into};
use itertools::Itertools;
use jujuba_model::{ChangeId, CommitId, RepoPath, Side};
use uuid::{Uuid, Version};

use crate::Anchor;

#[cfg(test)]
mod tests;

/// A comment that the user wrote on a range of commits. The comment as written changes only with the user's own edits.
/// Where it shows after the agent rewrote its commits is another `Comment`, which the app derives from the written one
/// and from jj's state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comment {
    pub id: CommentId,
    pub commits: ChangeRange,

    /// The commit that the comment was written on: the newest commit of its range at the time. The app follows the
    /// comment's file from this commit when the agent moves the file.
    pub written_on: CommitId,

    /// What the comment refers to within its commits.
    pub targets: CommentTargets,

    pub body: Body,

    /// Whether the user yanked the current body.
    pub yanked: bool,
}

/// The ID of a comment: a UUIDv7, so that IDs sort in the order the comments were written, and so that two instances
/// of the app that share a database never create the same ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Display, Into)]
pub struct CommentId(Uuid);

impl CommentId {
    /// Returns a new ID, from the current time and random bits.
    pub fn generate() -> Self {
        Self(Uuid::now_v7())
    }
}

impl TryFrom<Uuid> for CommentId {
    type Error = InvalidCommentId;

    fn try_from(uuid: Uuid) -> Result<Self, Self::Error> {
        if uuid.get_version() == Some(Version::SortRand) {
            Ok(Self(uuid))
        } else {
            Err(InvalidCommentId(uuid))
        }
    }
}

/// A UUID that isn't a UUIDv7, so it isn't the ID of a comment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0} isn't a UUIDv7, so it isn't the ID of a comment")]
pub struct InvalidCommentId(Uuid);

/// The commits of a range, named by their change IDs, newest first, as the stack orders them. One commit is the range
/// of one change. It is never empty.
///
/// A comment's range holds every change that the range had when the comment was written, so that it still names the
/// commits after the agent abandoned or squashed some of them.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ChangeRange(Box<[ChangeId]>);

impl ChangeRange {
    /// The range of `changes`, newest first, or `None` if there are none.
    pub fn new(changes: impl Into<Box<[ChangeId]>>) -> Option<Self> {
        let changes = changes.into();

        (!changes.is_empty()).then_some(Self(changes))
    }

    /// The range of `change` alone.
    pub fn one(change: ChangeId) -> Self {
        Self([change].into())
    }

    /// The changes of the range, newest first.
    pub fn changes(&self) -> &[ChangeId] {
        &self.0
    }

    pub fn newest(&self) -> &ChangeId {
        self.0.first().expect("a range isn't empty")
    }

    pub fn oldest(&self) -> &ChangeId {
        self.0.last().expect("a range isn't empty")
    }

    /// Whether the range is one commit.
    pub fn is_one(&self) -> bool {
        self.0.len() == 1
    }
}

/// The locations a comment refers to, in selection order.
#[derive(Clone, Debug, PartialEq, Eq, derive_more::Deref)]
#[deref(forward)]
pub struct CommentTargets(Box<[CommentTarget]>);

impl CommentTargets {
    pub fn new(targets: impl Into<Box<[CommentTarget]>>) -> Option<Self> {
        let targets = targets.into();

        (!targets.is_empty()).then_some(Self(targets))
    }

    pub fn one(target: CommentTarget) -> Self {
        Self([target].into())
    }

    pub fn first(&self) -> &CommentTarget {
        &self.0[0]
    }
}

/// What a comment refers to, within its commits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommentTarget {
    /// The commits as a whole.
    Commits,

    /// Text of the description of one of the commits, such as lines or a token, written at `level`.
    Description {
        change: ChangeId,
        anchor: Anchor,
        level: TextLevel,
    },

    /// A directory as a whole, at this path: the files under it.
    Directory(RepoPath),

    /// A file as a whole.
    File { path: RepoPath },

    /// Text of a file on one side of the diff of the commits, such as lines or a token, written at `level`. The new
    /// side is the version that the newest commit that changes the file leaves, and the old side is the version before
    /// the oldest commit that changes it.
    Text {
        path: RepoPath,
        side: Side,
        anchor: Anchor,
        level: TextLevel,
    },
}

impl CommentTarget {
    /// The anchor of the text that the comment refers to, if it refers to text.
    pub fn anchor(&self) -> Option<&Anchor> {
        match self {
            Self::Commits | Self::Directory(_) | Self::File { .. } => None,
            Self::Description { anchor, .. } | Self::Text { anchor, .. } => Some(anchor),
        }
    }
}

/// The level of the review tree that a comment on text was written at, which tells apart comments on the same text,
/// such as a comment on a hunk and one on all the lines of the hunk. The store keeps the names of the levels, such as
/// `hunk`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, strum::EnumString, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
pub enum TextLevel {
    /// The entry of a description, as a whole. A comment on a file's entry is on the file rather than on its text.
    Entry,
    Hunk,
    Line,
    Token,
}

/// The text of a comment, which isn't blank.
#[derive(Clone, Debug, PartialEq, Eq, AsRef, Display)]
#[as_ref(str)]
pub struct Body(Box<str>);

impl Body {
    /// Returns `text` without its leading blank lines and trailing whitespace, or `None` if `text` is blank.
    pub fn new(text: &str) -> Option<Self> {
        let text = text.trim_end();
        let content = text.find(|char: char| !char.is_whitespace())?;
        let start = text[..content].rfind('\n').map_or(0, |newline| newline + 1);

        Some(Self(text[start..].into()))
    }
}

/// Orders `comments` in review order, for the comments list and the Markdown.
///
/// The ranges of commits come from the oldest commit to the newest, the reverse of `stack` (which is newest first), by
/// their oldest commit, and a range comes before the shorter ranges with the same oldest commit, as a range shows
/// before the commits in it. The ranges with an end that isn't in the stack come after them, in the order of their
/// change IDs. Within a range, the comments on the commits as a whole come first, then those on the descriptions, from
/// the oldest commit to the newest, then those on directories and files, in the order of their paths, where a directory
/// comes before the files under it. Within a file, the comments on the whole file come first, then those on its text.
///
/// The comments on text of a description or of a file come in the order of `position`, which returns where the app
/// shows a comment, such as the row of the diff that it shows the comment under. An anchor's line numbers can't order
/// them, because an outdated comment's anchor refers to the version that it was written on, and a moved one's to the
/// current version. Comments at the same position come in the order of their IDs, which is the order in which they
/// were written.
pub fn in_review_order<'c, 's, P: Ord>(
    stack: impl IntoIterator<Item = &'s ChangeId>,
    comments: impl IntoIterator<Item = &'c Comment>,
    position: impl Fn(&Comment) -> P,
) -> impl DoubleEndedIterator<Item = &'c Comment> + ExactSizeIterator {
    let positions: HashMap<_, _, foldhash::fast::RandomState> = stack
        .into_iter()
        .enumerate()
        .map(|(index, change)| (change, index))
        .collect();

    comments.into_iter().sorted_by_cached_key(|&comment| {
        let commits = &comment.commits;
        let range = match (positions.get(commits.newest()), positions.get(commits.oldest())) {
            (Some(&newest), Some(&oldest)) => RangeOrder::InStack {
                oldest: Reverse(oldest),
                newest,
            },
            _ => RangeOrder::OutOfStack,
        };

        let section = match comment.targets.first() {
            CommentTarget::Commits => Section::Commits,
            CommentTarget::Directory(path) => Section::File { path, position: None },
            CommentTarget::Description { change, .. } => Section::Description {
                commit: Reverse(positions.get(change).copied()),
                position: position(comment),
            },
            CommentTarget::File { path, .. } => Section::File { path, position: None },
            CommentTarget::Text { path, .. } => Section::File {
                path,
                position: Some(position(comment)),
            },
        };

        (range, commits, section, comment.id)
    })
}

/// The position of a range of commits in review order: in-stack ranges by their oldest commit first, with wider ranges
/// before narrower ones, then ranges with an end outside the stack.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum RangeOrder {
    InStack { oldest: Reverse<usize>, newest: usize },
    OutOfStack,
}

/// The part of a range of commits that a comment belongs to, which orders the comments within the range.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Section<'a, P> {
    Commits,

    Description {
        /// The position of the description's commit in the stack, reversed so older commits come first and commits
        /// outside the stack come last.
        commit: Reverse<Option<usize>>,

        /// Where the app shows the comment.
        position: P,
    },

    /// A file, or a directory, whose path comes before the paths of the files under it.
    File {
        path: &'a RepoPath,

        /// Where the app shows the comment, or `None` for a comment on the whole file or directory.
        position: Option<P>,
    },
}
