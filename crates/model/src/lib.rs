//! The identifiers and values that jujuba's crates share. They don't depend on jj-lib, so that the crates that only
//! work with review data don't have to build it.

use std::{cmp::Ordering, num::NonZeroU32, ops::Range, sync::Arc};

use derive_more::{AsRef, Display, From, Into};
use serde::{Deserialize, Serialize};

#[cfg(test)]
mod tests;

/// The ID of a jj change, in jj's reverse-hex form, such as `kxqzvrmnlpwtsoyuzzmlntkvpnyrqkwq`.
///
/// jj's Git backend, the only one that jujuba opens, gives every change an ID of 16 bytes, which the reverse-hex form
/// writes as 32 letters from `k` to `z`, one per half byte.
///
/// A change keeps its ID when it is rewritten, for example when an agent amends it, so the review of a change is
/// stored under this ID. Cloning it only counts a reference, because every reload of the stack and of the review tree
/// copies the IDs of all the commits.
///
/// It serializes as the string, and deserializing checks the string as [`ChangeId::new`] does.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, AsRef, Display, Serialize, Deserialize)]
#[as_ref(forward)]
#[serde(try_from = "Arc<str>")]
pub struct ChangeId(Arc<str>);

impl ChangeId {
    /// Returns `id` as a change ID, if it is the full ID of a change in jj's reverse-hex form.
    pub fn new(id: impl Into<Arc<str>>) -> Result<Self, InvalidChangeId> {
        let id = id.into();
        if id.len() == 32 && id.bytes().all(|byte| matches!(byte, b'k'..=b'z')) {
            Ok(Self(id))
        } else {
            Err(InvalidChangeId(id))
        }
    }
}

impl TryFrom<Arc<str>> for ChangeId {
    type Error = InvalidChangeId;

    fn try_from(id: Arc<str>) -> Result<Self, Self::Error> {
        Self::new(id)
    }
}

/// A string that isn't the full ID of a jj change in reverse-hex form.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} isn't the ID of a jj change, which is 32 letters from `k` to `z`")]
pub struct InvalidChangeId(Arc<str>);

/// The ID of a jj commit, as 40 lowercase hexadecimal digits, which is how jj's Git backend, the only one that jujuba
/// opens, writes the ID of 20 bytes.
///
/// A rewrite gives a commit a new ID, so the ID names one version of a change, such as the version that a comment was
/// written on.
///
/// It serializes as the string, and deserializing checks the string as [`CommitId::new`] does.
#[derive(Clone, Debug, PartialEq, Eq, Hash, AsRef, Display, Serialize, Deserialize)]
#[as_ref(forward)]
#[serde(try_from = "Arc<str>")]
pub struct CommitId(Arc<str>);

impl CommitId {
    /// Returns `id` as a commit ID, if it is the full ID of a commit in lowercase hex.
    pub fn new(id: impl Into<Arc<str>>) -> Result<Self, InvalidCommitId> {
        let id = id.into();
        if id.len() == 40 && id.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')) {
            Ok(Self(id))
        } else {
            Err(InvalidCommitId(id))
        }
    }
}

impl TryFrom<Arc<str>> for CommitId {
    type Error = InvalidCommitId;

    fn try_from(id: Arc<str>) -> Result<Self, Self::Error> {
        Self::new(id)
    }
}

/// A string that isn't the full ID of a jj commit in hex.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} isn't the ID of a jj commit, which is 40 lowercase hexadecimal digits")]
pub struct InvalidCommitId(Arc<str>);

/// The path of a file relative to the root of its workspace, as jj writes it: components that aren't empty, with `/`
/// between them.
///
/// These are the rules of jj's own `RepoPath` for any path but the root, so a path of a file that jj holds converts
/// into it, and back, without failing. Like jj, it accepts any other component, also `.` and `..`, which jj only
/// refuses when it writes the file into a working copy.
///
/// Paths sort component by component, as jj and the files pane list them, so `a/b` comes before `a.txt`. Cloning a
/// path only counts a reference, for the same reason as for [`ChangeId`].
///
/// It serializes as the string, and deserializing checks the string as [`RepoPath::new`] does.
#[derive(Clone, Debug, PartialEq, Eq, Hash, AsRef, Display, Serialize, Deserialize)]
#[as_ref(forward)]
#[serde(try_from = "Arc<str>")]
pub struct RepoPath(Arc<str>);

impl RepoPath {
    /// Returns `path` as the path of a file, if it is relative to the workspace root and its components, with `/`
    /// between them, aren't empty.
    pub fn new(path: impl Into<Arc<str>>) -> Result<Self, InvalidRepoPath> {
        let path = path.into();
        if path.split('/').all(|component| !component.is_empty()) {
            Ok(Self(path))
        } else {
            Err(InvalidRepoPath(path))
        }
    }

    /// The last component of the path.
    pub fn file_name(&self) -> &str {
        self.0.rsplit('/').next().unwrap_or(&self.0)
    }

    /// The number of directories that the path is under.
    pub fn depth(&self) -> usize {
        self.0.matches('/').count()
    }

    /// Whether the path is under the directory `directory`, at any depth.
    pub fn is_under(&self, directory: &RepoPath) -> bool {
        self.0
            .strip_prefix(&*directory.0)
            .is_some_and(|rest| rest.starts_with('/'))
    }
}

impl TryFrom<Arc<str>> for RepoPath {
    type Error = InvalidRepoPath;

    fn try_from(path: Arc<str>) -> Result<Self, Self::Error> {
        Self::new(path)
    }
}

impl Ord for RepoPath {
    /// Orders the paths component by component, as jj does. Since no component is empty, comparing the bytes with `/`
    /// below every other byte gives that order without splitting the paths.
    fn cmp(&self, other: &Self) -> Ordering {
        let key = |byte: u8| match byte {
            b'/' => 0,
            byte => u16::from(byte) + 1,
        };
        self.0.bytes().map(key).cmp(other.0.bytes().map(key))
    }
}

impl PartialOrd for RepoPath {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// A string that isn't the path of a file as jj writes it.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} isn't the path of a file, which is components that aren't empty, with `/` between them")]
pub struct InvalidRepoPath(Arc<str>);

/// The ID of a hunk, which the `diff` crate computes from the hunk's content, so that a hunk keeps its ID when the
/// lines around it change. Review marks store it, so the `diff` crate documents exactly which bytes it hashes.
///
/// Any 128-bit value converts into it, because whether a value is the hash of a hunk can't be checked without the hunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, From, Into, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HunkId(u128);

/// The number of a line in a file, starting at 1.
///
/// It is 32 bits wide, because the line diff can't handle more lines than that anyway.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Display, From, Into, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LineNumber(NonZeroU32);

impl LineNumber {
    /// The number of the line at `index`, counted from 0.
    ///
    /// # Panics
    ///
    /// If `index` is `u32::MAX`, whose line number doesn't fit.
    pub fn from_index(index: u32) -> Self {
        Self(
            NonZeroU32::MIN
                .checked_add(index)
                .expect("an index below `u32::MAX` has a line number"),
        )
    }

    /// The index of the line, counted from 0.
    pub fn index(self) -> u32 {
        self.0.get() - 1
    }

    /// The number of the line, counted from 1.
    pub fn get(self) -> u32 {
        self.0.get()
    }
}

/// A position in a text, between two characters: a line, and a byte of the line. Positions order as they come in the
/// text.
///
/// The byte after the last character of a line is the position of its line feed, so the text from the start of a line
/// to the start of the next one is the whole line with its line feed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TextPosition {
    pub line: LineNumber,

    /// The byte of the line, counted from 0.
    pub byte: usize,
}

impl TextPosition {
    /// The start of `line`.
    pub fn line_start(line: LineNumber) -> Self {
        Self { line, byte: 0 }
    }

    /// The line of the character before the position, which is the line before at the start of a line, or `None` at
    /// the start of the text.
    pub fn line_before(self) -> Option<LineNumber> {
        match self.byte {
            0 => self.line.index().checked_sub(1).map(LineNumber::from_index),
            _ => Some(self.line),
        }
    }
}

/// A change of an old text into a new text: the new text has the text between the positions `new` where the old text
/// has the text between the positions `old`. The `diff` crate computes these changes, and review comments follow them
/// to the new position of their text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextChange {
    /// The removed text, or, when the change removes none, an empty range at the old position where the added text
    /// goes.
    pub old: Range<TextPosition>,

    /// The added text, or, when the change adds none, an empty range at the new position where the removed text was.
    pub new: Range<TextPosition>,
}

/// A side of a diff. The store keeps the names `old` and `new`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(strum::Display, strum::EnumString, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
pub enum Side {
    /// The parent's version of the file, which holds the removed lines.
    Old,

    /// The commit's version of the file, which holds the added lines.
    New,
}

/// How the diffs highlight what changed within their hunks. The user picks one for all files, which the app keeps in
/// the state of its interface.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, strum::Display, Serialize, Deserialize)]
#[strum(serialize_all = "lowercase")]
#[serde(rename_all = "lowercase")]
pub enum DiffMode {
    /// The tokens that changed in the syntax tree, as difftastic finds them.
    #[default]
    Semantic,

    /// The words that changed within each pair of removed and added lines.
    Word,

    /// The whole removed and added lines.
    Line,
}
