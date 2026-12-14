//! The review tree of jujuba, the selection and the movements over it.
//!
//! The tree has one level of nodes per kind of thing that the user reviews: the stack at the root, its commits, the
//! entries of each commit (its description and its files), the hunks of each entry, the lines of each hunk and the
//! tokens of each line. A description has one hunk, which holds its lines. The app builds a [`Tree`] with
//! [`Tree::builder`].
//!
//! One [`Selection`] selects nodes of a tree by positions and a [`Level`]. Every movement in [`Movement`] follows the
//! same rules at every level. Movements are also designed to be reversible: an action followed by its opposite (such
//! as descending a level then ascending back, or stepping forward then back) returns the selection to its prior state
//! unless the first movement was a boundary no-op.
//!
//! The files of a commit are also grouped into [`Folder`]s, which aren't a level of the tree but runs of entries: the
//! files under each directory. The files pane lists them as rows, which [`Folds`] gives, and a
//! selection can start or end at a folder.
//!
//! The commits are in the order that the caller gives, which should be the order of `jj log`: topological, newest
//! first. The history may have merges, so the tree assumes nothing about how the commits relate.

use strum::{EnumCount, EnumIter, FromRepr};

pub use rows::{FileLayout, Folds, Part, PartId};
pub use selection::{Moved, Movement, OwnedKey, Restored, Selection, SelectionKeys, Step, Within};
pub use tree::{
    CommitBuilder, EntryKey, FileBuilder, FilesBuilder, Folder, HunkBuilder, Key, LineBuilder, LineKey, Node, NodeId,
    Tree, TreeBuilder,
};

mod rows;
mod selection;
mod tree;

#[cfg(test)]
mod fixture;

/// A level of the tree, ordered from the root down, so that a deeper level compares greater.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, EnumCount, EnumIter, FromRepr)]
pub enum Level {
    /// The stack, which is the root of the tree. It holds the commits, but a selection never selects it.
    Root,
    Commit,

    /// A description or a file of a commit.
    Entry,

    Hunk,

    /// A line of a hunk.
    Line,

    Token,
}

impl Level {
    /// The level below this one, or `None` for the tokens.
    fn child(self) -> Option<Self> {
        Self::from_repr(self as usize + 1)
    }

    /// The level above this one, or `None` for the root.
    fn parent(self) -> Option<Self> {
        Self::from_repr((self as usize).checked_sub(1)?)
    }
}
