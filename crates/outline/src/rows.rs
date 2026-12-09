//! The rows of a commit's entries, as the files pane lists them: the entries, and the folders, each before what it
//! holds. A closed folder hides the rows inside it, and the movements at the entry level step over it as one row.

use std::{collections::BTreeSet, sync::Arc};

use model::RepoPath;
use serde::{Deserialize, Serialize};

use crate::{Folder, Level, Node, NodeId, Tree};

/// Which folders the files pane shows as rows, and which of those are closed. A folder is closed by its directory, so
/// the same folder is closed in every commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folds {
    /// The pane caches and saved view state retain snapshots of these paths across frames.
    closed: Arc<BTreeSet<RepoPath>>,

    layout: FileLayout,
}

impl Folds {
    pub fn layout(&self) -> FileLayout {
        self.layout
    }

    pub fn set_layout(&mut self, layout: FileLayout) {
        self.layout = layout;
    }

    /// Whether the folder of `directory` is closed.
    pub fn is_closed(&self, directory: &RepoPath) -> bool {
        self.closed.contains(directory)
    }

    /// Closes the folder of `directory`, and returns whether it was open.
    pub fn close(&mut self, directory: RepoPath) -> bool {
        if self.is_closed(&directory) {
            return false;
        }

        Arc::make_mut(&mut self.closed).insert(directory)
    }

    /// Opens the folder of `directory`, and returns whether it was closed.
    pub fn open(&mut self, directory: &RepoPath) -> bool {
        if !self.is_closed(directory) {
            return false;
        }

        Arc::make_mut(&mut self.closed).remove(directory)
    }

    /// Returns the rows of `commit`, from the first: its entries and its folders that are rows, without those inside a
    /// closed folder.
    pub fn rows<'t, H>(&self, commit: Node<'t, H>) -> impl Iterator<Item = Part<'t, H>> {
        std::iter::successors(self.first_row(commit), |&row| self.next_row(row))
    }

    /// Returns the first row of `commit`, or `None` if it has no entries.
    pub fn first_row<'t, H>(&self, commit: Node<'t, H>) -> Option<Part<'t, H>> {
        let entries = commit.bounds_at(Level::Entry);

        (!entries.is_empty()).then(|| self.first_row_at(commit, entries.start, None))
    }

    /// Returns the last row of `commit` that isn't inside a closed folder, or `None` if it has no entries.
    pub fn last_row<'t, H>(&self, commit: Node<'t, H>) -> Option<Part<'t, H>> {
        let entries = commit.bounds_at(Level::Entry);
        let last = entries.end.checked_sub(1).filter(|&last| last >= entries.start)?;

        Some(self.shown_row(commit.tree().node_at(Level::Entry, last), entries.end))
    }

    /// Returns the row after `row`, an entry or a folder that is a row, in its commit, stepping over the rows inside a
    /// closed folder, or `None` after the last row.
    pub fn next_row<'t, H>(&self, row: Part<'t, H>) -> Option<Part<'t, H>> {
        let (commit, after) = match row {
            Part::Folder(folder) if !self.hides(folder) => {
                return Some(self.first_row_at(folder.first().parent()?, folder.range().start, Some(folder)));
            }
            Part::Folder(folder) => (folder.first().parent()?, folder.range().end),
            Part::Node(entry) => (entry.parent()?, entry.index() + 1),
        };

        (after < commit.bounds_at(Level::Entry).end).then(|| self.first_row_at(commit, after, None))
    }

    /// Returns the row before `row`, an entry or a folder that is a row, in its commit, stepping over the rows inside a
    /// closed folder, or `None` before the first row.
    pub fn previous_row<'t, H>(&self, row: Part<'t, H>) -> Option<Part<'t, H>> {
        let node = row.node();
        let tree = node.tree();
        let commit = node.parent()?;
        let start = row.range().start;
        // The folders that start with the row and hold it come right before it, the outermost first.
        let mut starting = tree.folders_starting_at(start);

        if let Part::Folder(folder) = row {
            starting.end = folder.index();
        }

        if self.layout == FileLayout::Tree
            && let Some(innermost) = starting.next_back()
        {
            return Some(Part::Folder(tree.folder_at(innermost)));
        }

        let before = start
            .checked_sub(1)
            .filter(|&before| before >= commit.bounds_at(Level::Entry).start)?;

        Some(self.shown_row(tree.node_at(Level::Entry, before), start))
    }

    /// Returns the innermost folder that is a row and holds `row`, but isn't `row`.
    pub fn parent_row<'t, H>(&self, row: Part<'t, H>) -> Option<Folder<'t, H>> {
        let folder = match row {
            Part::Folder(folder) => folder.parent(),
            Part::Node(entry) => entry.folder(),
        };

        folder.filter(|_| self.layout == FileLayout::Tree)
    }

    /// Returns the closed folders that are rows and hold `part`, from the innermost.
    pub fn closed_around<'t, H>(&self, part: Part<'t, H>) -> impl Iterator<Item = Folder<'t, H>> {
        let first = match part {
            Part::Folder(folder) => folder.parent(),
            Part::Node(node) => node.ancestor(Level::Entry).and_then(Node::folder),
        };

        std::iter::successors(first, |folder| folder.parent()).filter(|&folder| self.hides(folder))
    }

    /// Whether `folder` is a row that hides the rows inside it. The folders are rows while the directories are.
    fn hides<H>(&self, folder: Folder<'_, H>) -> bool {
        self.layout == FileLayout::Tree && self.is_closed(folder.key())
    }

    /// Returns the first row at the entry `entry` of `commit`: the outermost folder that is a row and starts there,
    /// after `after` if given, or else the entry.
    fn first_row_at<'t, H>(&self, commit: Node<'t, H>, entry: u32, after: Option<Folder<'t, H>>) -> Part<'t, H> {
        let tree = commit.tree();
        let mut starting = tree.folders_starting_at(entry);

        if let Some(after) = after {
            starting.start = after.index() + 1;
        }

        match starting.next().filter(|_| self.layout == FileLayout::Tree) {
            Some(outermost) => Part::Folder(tree.folder_at(outermost)),
            None => Part::Node(tree.node_at(Level::Entry, entry)),
        }
    }

    /// Returns the row that shows `entry`: the entry, or else the outermost closed folder that hides it and ends at or
    /// before `end`. The folders that hold `entry` and reach past `end` hold the row at `end` too, so they are open.
    fn shown_row<'t, H>(&self, entry: Node<'t, H>, end: u32) -> Part<'t, H> {
        std::iter::successors(entry.folder(), |folder| folder.parent())
            .take_while(|folder| folder.range().end <= end)
            .filter(|&folder| self.hides(folder))
            .last()
            .map_or(Part::Node(entry), Part::Folder)
    }
}

impl Default for Folds {
    /// Every folder open, and the directories as rows.
    fn default() -> Self {
        Self {
            closed: Arc::default(),
            layout: FileLayout::Tree,
        }
    }
}

/// How the files pane lists the paths of a commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, strum::Display)]
pub enum FileLayout {
    // The order keeps the Postcard bytes of the saved boolean that controlled directory rows.
    #[strum(serialize = "flat list")]
    Flat,

    #[strum(serialize = "tree")]
    Tree,
}

/// A part of the tree that a selection can start or end at: a node, or a folder, which stands for its entries.
pub enum Part<'t, H> {
    Node(Node<'t, H>),
    Folder(Folder<'t, H>),
}

impl<'t, H> Part<'t, H> {
    /// Returns the ID of the part, which stays valid as long as the tree exists.
    pub fn id(self) -> PartId {
        match self {
            Self::Node(node) => PartId::Node(node.id()),
            Self::Folder(folder) => PartId::Folder {
                generation: folder.tree().generation(),
                index: folder.index(),
            },
        }
    }

    /// Returns the node of the part, or, for a folder, its first entry, which a movement to a child starts from.
    pub fn node(self) -> Node<'t, H> {
        match self {
            Self::Node(node) => node,
            Self::Folder(folder) => folder.first(),
        }
    }

    pub fn level(self) -> Level {
        self.node().level()
    }

    /// Returns the indices of the entries of a folder, or of the entry, or the index of another node.
    pub(crate) fn range(self) -> std::ops::Range<u32> {
        match self {
            Self::Node(node) => node.index()..node.index() + 1,
            Self::Folder(folder) => folder.range(),
        }
    }

    /// Returns the order of the part among the rows of the files pane: a folder comes before what it holds.
    pub(crate) fn row_order(self) -> (u32, bool, u32) {
        match self {
            Self::Folder(folder) => (folder.range().start, false, folder.index()),
            Self::Node(node) => (node.index(), true, 0),
        }
    }
}

impl<H> Clone for Part<'_, H> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<H> Copy for Part<'_, H> {}

impl<H> PartialEq for Part<'_, H> {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Node(node), Self::Node(other)) => node.id() == other.id(),
            (Self::Folder(folder), Self::Folder(other)) => folder == other,
            _ => false,
        }
    }
}

/// The ID of a [`Part`], which doesn't borrow the tree, as [`NodeId`] for a node. It is only valid in the tree that it
/// came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PartId {
    Node(NodeId),

    /// The folder at this index of the tree's folders, in the tree of this generation.
    Folder {
        generation: u64,
        index: u32,
    },
}

impl<H> Tree<H> {
    /// Returns the part with the ID `id`, or `None` if `id` comes from another tree.
    pub fn part(&self, id: PartId) -> Option<Part<'_, H>> {
        match id {
            PartId::Node(id) => self.node(id).map(Part::Node),
            PartId::Folder { generation, index } => {
                (generation == self.generation()).then(|| Part::Folder(self.folder_at(index)))
            }
        }
    }
}
