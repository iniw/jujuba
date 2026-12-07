use std::{
    cmp,
    ops::Range,
    sync::atomic::{AtomicU64, Ordering},
};

use model::{ChangeId, LineNumber, RepoPath, Side};
use serde::{Deserialize, Serialize};
use strum::{EnumCount, IntoEnumIterator};

use crate::Level;

#[cfg(test)]
mod tests;

/// The review tree of a stack, which [`Tree::builder`] builds.
///
/// `H` is the type of the hunks' keys, such as a hash of each hunk's content. A hunk's key must stay the same when the
/// agent rewrites the code around the hunk.
pub struct Tree<H> {
    /// The number that tells this tree's [`NodeId`]s from those of other trees.
    generation: u64,

    nodes: Nodes<H>,
}

impl<H> Tree<H> {
    /// Returns a builder for a tree with no commits yet.
    ///
    /// ```
    /// # use model::{ChangeId, LineNumber, RepoPath, Side};
    /// # use outline::{LineKey, Tree};
    /// let line = |side, index| LineKey { side, number: LineNumber::from_index(index) };
    ///
    /// let change = ChangeId::new("kxqzvrmnlpwtsoyuzzmlntkvpnyrqkwq")?;
    /// let mut tree = Tree::builder();
    /// let mut commit = tree.commit(change.clone());
    /// commit.description(change, 0xdead_u128).line(line(Side::New, 0));
    ///
    /// let mut files = commit.files();
    /// let mut file = files.file(RepoPath::new("src/lib.rs")?);
    /// let mut hunk = file.hunk(0x5eed_u128);
    /// hunk.line(line(Side::Old, 40));
    /// hunk.line(line(Side::New, 40)).tokens(5);
    ///
    /// let tree = tree.build();
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn builder() -> TreeBuilder<H> {
        let mut builder = TreeBuilder {
            nodes: Nodes {
                links: Default::default(),
                changes: Vec::new(),
                entries: Vec::new(),
                hunk_keys: Vec::new(),
                lines: Vec::new(),
                token_count: 0,
                folders: Vec::new(),
            },
        };
        builder.nodes.add_root();

        builder
    }

    /// Returns a builder for a tree with no commits yet, which reuses the memory of this tree, so that building the
    /// next tree of a reload allocates less. Where this tree used less than a quarter of a buffer, which a much larger
    /// tree before it left behind, it frees the rest.
    pub fn into_builder(self) -> TreeBuilder<H> {
        let mut nodes = self.nodes;
        for links in &mut nodes.links {
            clear_for_reuse(&mut links.parents);
            clear_for_reuse(&mut links.first_children);
        }
        clear_for_reuse(&mut nodes.changes);
        clear_for_reuse(&mut nodes.entries);
        clear_for_reuse(&mut nodes.hunk_keys);
        clear_for_reuse(&mut nodes.lines);
        clear_for_reuse(&mut nodes.folders);
        nodes.token_count = 0;
        nodes.add_root();

        TreeBuilder { nodes }
    }

    pub fn root(&self) -> Node<'_, H> {
        self.node_at(Level::Root, 0)
    }

    /// Returns the node with the ID `id`, or `None` if `id` comes from another tree, such as the tree before a
    /// reload.
    pub fn node(&self, id: NodeId) -> Option<Node<'_, H>> {
        (id.generation == self.generation).then(|| self.node_at(id.level, id.index))
    }

    /// Returns the nodes at `level`, in document order.
    pub fn nodes(&self, level: Level) -> impl DoubleEndedIterator<Item = Node<'_, H>> {
        self.nodes_in(level, 0..self.len(level))
    }

    /// Returns the number that tells this tree's nodes from those of other trees.
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// Returns the nodes at `level` whose indices are in `indices`, in document order.
    pub(crate) fn nodes_in(&self, level: Level, indices: Range<u32>) -> impl DoubleEndedIterator<Item = Node<'_, H>> {
        indices.map(move |index| self.node_at(level, index))
    }

    /// Returns the number of nodes at `level`.
    pub(crate) fn len(&self, level: Level) -> u32 {
        self.nodes.len(level)
    }

    pub(crate) fn node_at(&self, level: Level, index: u32) -> Node<'_, H> {
        Node {
            tree: self,
            level,
            index,
        }
    }

    pub(crate) fn folder_at(&self, index: u32) -> Folder<'_, H> {
        Folder { tree: self, index }
    }

    /// Returns the indices of the folders whose first entry is `entry`, from the outermost.
    pub(crate) fn folders_starting_at(&self, entry: u32) -> Range<u32> {
        self.nodes.folders_starting_at(entry)
    }
}

/// Builds a [`Tree`] in document order: each node is added under the last node of the level above.
pub struct TreeBuilder<H> {
    nodes: Nodes<H>,
}

impl<H> TreeBuilder<H> {
    /// Adds a commit of `change` after the last one, without entries. The commits should come in the order of
    /// `jj log`: topological, newest first.
    pub fn commit(&mut self, change: ChangeId) -> CommitBuilder<'_, H> {
        let nodes = &mut self.nodes;
        nodes.end_folders(|_| false);
        nodes.push_links(Level::Commit);
        nodes.changes.push(change);

        CommitBuilder { nodes }
    }

    pub fn build(mut self) -> Tree<H> {
        static NEXT_GENERATION: AtomicU64 = AtomicU64::new(0);

        self.nodes.end_folders(|_| false);
        for level in Level::iter() {
            if let Some(child) = level.child() {
                let len = self.nodes.len(child);
                self.nodes.links[level as usize].first_children.push(len);
            }
        }

        debug_assert!(
            (0..self.nodes.len(Level::Hunk)).all(|hunk| {
                let (_, lines) = self
                    .nodes
                    .children(Level::Hunk, hunk)
                    .expect("the hunk level has a level below it");
                !lines.is_empty()
            }),
            "every hunk has lines"
        );

        Tree {
            generation: NEXT_GENERATION.fetch_add(1, Ordering::Relaxed),
            nodes: self.nodes,
        }
    }
}

impl<H: Clone> TreeBuilder<H> {
    /// Adds a copy of `commit`, a commit of another tree, with everything under it, after the last commit. It gives
    /// the same tree as adding the commit again with [`commit`](Self::commit) and the builders under it, but copies the
    /// nodes level by level, so that a reload can copy the commits that didn't change from the old tree rather than
    /// build them again.
    ///
    /// # Panics
    ///
    /// If `commit` isn't a commit.
    pub fn copy_commit(&mut self, commit: Node<'_, H>) {
        assert_eq!(commit.level, Level::Commit, "only a commit can be copied");
        let (source, index) = (&commit.tree.nodes, commit.index);
        let nodes = &mut self.nodes;

        nodes.end_folders(|_| false);
        let source_entries = source.descendants_start(Level::Commit, index, Level::Entry)
            ..source.descendants_start(Level::Commit, index + 1, Level::Entry);
        let source_folders = source.folders_starting_at(source_entries.start).start
            ..source.folders_starting_at(source_entries.end).start;
        let (entries, folders) = (nodes.len(Level::Entry), index32(nodes.folders.len()));
        nodes.folders.extend(
            source.folders[source_folders.start as usize..source_folders.end as usize]
                .iter()
                .map(|folder| FolderData {
                    key: folder.key.clone(),
                    entries: folder.entries.start - source_entries.start + entries
                        ..folder.entries.end - source_entries.start + entries,
                    parent: folder.parent.map(|parent| parent - source_folders.start + folders),
                }),
        );

        nodes.push_links(Level::Commit);
        nodes.changes.push(source.changes[index as usize].clone());

        // The indices of the source and of the copy at each level differ by the number of nodes before the commit
        // in each tree, so each link moves by the difference of its level's starts.
        let (mut source_parents, mut parents) = (index, nodes.len(Level::Commit) - 1);
        for level in [Level::Entry, Level::Hunk, Level::Line] {
            let child = level
                .child()
                .expect("the levels above the tokens have a level below them");
            let range = source.descendants_start(Level::Commit, index, level)
                ..source.descendants_start(Level::Commit, index + 1, level);
            let (source_children, children) = (source.descendants_start(Level::Commit, index, child), nodes.len(child));
            let start = nodes.len(level);

            let source_links = source.links(level);
            let links = &mut nodes.links[level as usize];
            let range_usize = range.start as usize..range.end as usize;
            links.parents.extend(
                source_links.parents[range_usize.clone()]
                    .iter()
                    .map(|&parent| parent - source_parents + parents),
            );
            links.first_children.extend(
                source_links.first_children[range_usize.clone()]
                    .iter()
                    .map(|&first_child| first_child - source_children + children),
            );

            match level {
                Level::Entry => nodes.entries.extend_from_slice(&source.entries[range_usize]),
                Level::Hunk => nodes.hunk_keys.extend_from_slice(&source.hunk_keys[range_usize]),
                Level::Line => {
                    nodes.lines.extend_from_slice(&source.lines[range_usize]);
                    nodes.token_count +=
                        source.descendants_start(Level::Commit, index + 1, Level::Token) - source_children;
                }
                Level::Root | Level::Commit | Level::Token => unreachable!("only the levels below a commit are copied"),
            }

            (source_parents, parents) = (range.start, start);
        }
    }
}

/// Adds the description of a commit, then, after [`CommitBuilder::files`], its files.
pub struct CommitBuilder<'b, H> {
    nodes: &'b mut Nodes<H>,
}

impl<'b, H> CommitBuilder<'b, H> {
    /// Adds the description of the commit, whose change is `change`, with its one hunk, whose key is `hunk`, and
    /// returns the builder of that hunk's lines. The hunk must get lines, as [`FileBuilder::hunk`] describes. A commit
    /// that stands for several commits should have no description, since each description belongs to its own commit.
    pub fn description(&mut self, change: ChangeId, hunk: H) -> HunkBuilder<'_, H> {
        let nodes = &mut *self.nodes;
        nodes.push_links(Level::Entry);
        nodes.entries.push(EntryKey::Description(change));
        nodes.push_links(Level::Hunk);
        nodes.hunk_keys.push(hunk);

        HunkBuilder { nodes }
    }

    /// Returns the builder of the commit's files, so that the description comes before the files in document order. A
    /// description after a file doesn't compile:
    ///
    /// ```compile_fail
    /// # use model::{ChangeId, RepoPath};
    /// # use outline::Tree;
    /// let change = ChangeId::new("kxqzvrmnlpwtsoyuzzmlntkvpnyrqkwq")?;
    /// let mut tree = Tree::<u128>::builder();
    /// let mut commit = tree.commit(change.clone());
    /// let mut files = commit.files();
    /// files.file(RepoPath::new("src/lib.rs")?);
    /// commit.description(change, 0);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn files(self) -> FilesBuilder<'b, H> {
        FilesBuilder { nodes: self.nodes }
    }
}

/// Adds the files of a commit.
pub struct FilesBuilder<'b, H> {
    nodes: &'b mut Nodes<H>,
}

impl<H> FilesBuilder<'_, H> {
    /// Adds a file after the last one, inside the folders of its directories. The files should come in the order of
    /// their paths, so that the files under each directory are a run of entries. When the caller breaks that order, a
    /// directory whose files aren't one run gets a folder for each run.
    pub fn file(&mut self, path: RepoPath) -> FileBuilder<'_, H> {
        let nodes = &mut *self.nodes;
        let path_str: &str = path.as_ref();
        // A folder stays unfinished while the path is under its directory.
        let mut parent = nodes.end_folders(|directory| path.is_under(directory));
        let open_depth = parent.map_or(0, |folder| {
            let directory: &str = nodes.folders[folder as usize].key.as_ref();
            directory.matches('/').count() + 1
        });
        for (end, _) in path_str.match_indices('/').skip(open_depth) {
            let directory = RepoPath::new(&path_str[..end]).expect("a prefix of a path up to a `/` is a path");
            parent = Some(nodes.start_folder(directory, parent));
        }

        nodes.push_links(Level::Entry);
        self.nodes.entries.push(EntryKey::File(path));

        FileBuilder { nodes: self.nodes }
    }
}

/// Adds the hunks of a file.
pub struct FileBuilder<'b, H> {
    nodes: &'b mut Nodes<H>,
}

impl<H> FileBuilder<'_, H> {
    /// Adds a hunk after the last one. The hunk must get lines, as every hunk of a diff has, because a range of nodes
    /// at the level below a hunk without lines would start or end outside that hunk. Debug builds check it.
    pub fn hunk(&mut self, key: H) -> HunkBuilder<'_, H> {
        self.nodes.push_links(Level::Hunk);
        self.nodes.hunk_keys.push(key);

        HunkBuilder { nodes: self.nodes }
    }
}

/// Adds the lines of a hunk of a file or of a description.
pub struct HunkBuilder<'b, H> {
    nodes: &'b mut Nodes<H>,
}

impl<H> HunkBuilder<'_, H> {
    /// Adds a line after the last one.
    pub fn line(&mut self, key: LineKey) -> LineBuilder<'_, H> {
        self.nodes.add_line(key)
    }
}

/// Adds the tokens of a line.
pub struct LineBuilder<'b, H> {
    nodes: &'b mut Nodes<H>,
}

impl<H> LineBuilder<'_, H> {
    /// Gives the line `count` tokens, such as its words. The tree knows a token by its index within its line, so the
    /// caller finds the token's text in the line's text when it needs it.
    pub fn tokens(self, count: u32) {
        self.nodes.token_count += count;
    }
}

/// A node of a [`Tree`], which borrows the tree.
pub struct Node<'t, H> {
    tree: &'t Tree<H>,
    level: Level,

    /// The index of the node within its level, in document order.
    index: u32,
}

impl<'t, H> Node<'t, H> {
    /// Returns the ID of the node, which stays valid as long as the tree exists.
    pub fn id(self) -> NodeId {
        NodeId {
            generation: self.tree.generation,
            level: self.level,
            index: self.index,
        }
    }

    pub fn level(self) -> Level {
        self.level
    }

    pub fn key(self) -> Key<'t, H> {
        let nodes = &self.tree.nodes;
        let index = self.index as usize;

        match self.level {
            Level::Root => Key::Root,
            Level::Commit => Key::Commit(&nodes.changes[index]),
            Level::Entry => Key::Entry(&nodes.entries[index]),
            Level::Hunk => Key::Hunk(&nodes.hunk_keys[index]),
            Level::Line => Key::Line(nodes.lines[index]),
            Level::Token => Key::Token(self.index_in_parent()),
        }
    }

    /// Returns the parent of the node, or `None` for the root.
    pub fn parent(self) -> Option<Self> {
        let (level, index) = self.tree.nodes.parent(self.level, self.index)?;

        Some(self.tree.node_at(level, index))
    }

    /// Returns the children of the node, in document order.
    pub fn children(self) -> impl DoubleEndedIterator<Item = Self> + ExactSizeIterator {
        let (level, indices) = self.child_indices();

        indices.map(move |index| self.tree.node_at(level, index))
    }

    /// Returns the child at `index` among the node's children, or `None` if the node has fewer children.
    pub fn child(self, index: usize) -> Option<Self> {
        let (level, indices) = self.child_indices();
        let index = indices.start.checked_add(u32::try_from(index).ok()?)?;

        indices.contains(&index).then(|| self.tree.node_at(level, index))
    }

    /// Returns the index of the node among its parent's children, from 0.
    pub fn index_in_parent(self) -> usize {
        match self.tree.nodes.parent(self.level, self.index) {
            Some((level, parent)) => {
                let first_sibling = self.tree.nodes.links(level).first_children[parent as usize];
                (self.index - first_sibling) as usize
            }
            None => 0,
        }
    }

    /// Returns the node's ancestor at `level`, or the node itself if it is at `level`. Returns `None` when `level` is
    /// below the node's level.
    pub fn ancestor(self, level: Level) -> Option<Self> {
        let index = self.ancestor_index(level)?;

        Some(self.tree.node_at(level, index))
    }

    /// Returns the path from the root to the node: the root, the node's ancestors from the top, and the node itself.
    pub fn path(self) -> impl DoubleEndedIterator<Item = Self> {
        Level::iter()
            .filter(move |&level| level <= self.level)
            .filter_map(move |level| self.ancestor(level))
    }

    /// Returns the nodes at `level` under this node, in document order: the node itself if it is at `level`, and
    /// nothing if `level` is above it.
    pub fn descendants(self, level: Level) -> impl DoubleEndedIterator<Item = Self> {
        let indices = if level < self.level {
            0..0
        } else {
            self.bounds_at(level)
        };

        self.tree.nodes_in(level, indices)
    }

    /// Returns the nodes at `level` after this node in document order, across parents: after its last descendant at
    /// `level`, or after its ancestor at `level`.
    pub fn following(self, level: Level) -> impl DoubleEndedIterator<Item = Self> {
        self.tree
            .nodes_in(level, self.bounds_at(level).end..self.tree.len(level))
    }

    /// Compares the node with `other`, a node of the same tree, in document order, in which a node comes before the
    /// nodes under it.
    pub fn cmp_in_document(self, other: Self) -> cmp::Ordering {
        let level = self.level.min(other.level);

        (self.ancestor_index(level), self.level).cmp(&(other.ancestor_index(level), other.level))
    }

    /// Returns the folders of a commit, each before the folders inside it, or nothing for another node.
    pub fn folders(self) -> impl DoubleEndedIterator<Item = Folder<'t, H>> + ExactSizeIterator {
        let tree = self.tree;
        let indices = match self.level {
            Level::Commit => {
                let entries = self.bounds_at(Level::Entry);
                tree.nodes.folders_starting_at(entries.start).start..tree.nodes.folders_starting_at(entries.end).start
            }
            _ => 0..0,
        };

        indices.map(move |index| Folder { tree, index })
    }

    /// Returns the innermost folder that holds an entry, or `None` for an entry outside folders and for another node.
    pub fn folder(self) -> Option<Folder<'t, H>> {
        let index = match self.level {
            Level::Entry => self.tree.nodes.innermost_folder_holding(self.index)?,
            _ => return None,
        };

        Some(Folder { tree: self.tree, index })
    }

    /// Returns the indices at `level` of the part of the document that this node takes. For a `level` at or above the
    /// node, it is the one index of its ancestor at `level`. For a `level` below it, it is the range of its descendants
    /// at `level`, which is empty when it has none.
    pub(crate) fn bounds_at(self, level: Level) -> Range<u32> {
        if let Some(ancestor) = self.ancestor_index(level) {
            return ancestor..ancestor + 1;
        }

        let nodes = &self.tree.nodes;

        nodes.descendants_start(self.level, self.index, level)
            ..nodes.descendants_start(self.level, self.index + 1, level)
    }

    pub(crate) fn index(self) -> u32 {
        self.index
    }

    /// Returns the tree of the node.
    pub(crate) fn tree(self) -> &'t Tree<H> {
        self.tree
    }

    /// Returns the index of the node's ancestor at `level`, or `None` when `level` is below the node's level.
    fn ancestor_index(self, level: Level) -> Option<u32> {
        let (mut node_level, mut index) = (self.level, self.index);
        while node_level > level {
            (node_level, index) = self.tree.nodes.parent(node_level, index)?;
        }

        (node_level == level).then_some(index)
    }

    /// Returns the level and the range of indices of the node's children.
    fn child_indices(self) -> (Level, Range<u32>) {
        self.tree
            .nodes
            .children(self.level, self.index)
            .unwrap_or((self.level, 0..0))
    }
}

impl<H> Clone for Node<'_, H> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<H> Copy for Node<'_, H> {}

/// The ID of a node, which doesn't borrow the tree, so that the caller can keep it while it changes a value that holds
/// the tree, such as a struct with the tree and a selection of it.
///
/// A node ID is only valid in the tree that it came from: the tree that a reload builds has new IDs, and
/// [`Tree::node`] returns `None` for an ID of another tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NodeId {
    generation: u64,
    level: Level,
    index: u32,
}

/// The key of a node, which identifies it among its siblings and survives a reload of the tree, as long as the user
/// would consider the node the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key<'t, H> {
    Root,
    Commit(&'t ChangeId),
    Entry(&'t EntryKey),
    Hunk(&'t H),
    Line(LineKey),

    /// The index of the token within its line.
    Token(usize),
}

/// The key of an entry of a commit.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EntryKey {
    /// The description of the commit of the change, which has one hunk that holds its lines.
    Description(ChangeId),

    File(RepoPath),
}

/// The key of a line: its number on one side of the diff.
///
/// A removed line is on the old side and an added line on the new side. A context line has a number on both sides,
/// and the caller should choose the same side for all context lines. A description's lines are on the new side.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LineKey {
    pub side: Side,
    pub number: LineNumber,
}

/// A folder of a commit: the files under a directory. They are a run of the commit's entries, because the files come in
/// the order of their paths. A folder holds at least one entry, and the folders of the directory's subdirectories are
/// inside it. It borrows the tree.
pub struct Folder<'t, H> {
    tree: &'t Tree<H>,
    index: u32,
}

impl<'t, H> Folder<'t, H> {
    /// Returns the directory that the folder holds the files under, such as `crates/jujuba` for
    /// `crates/jujuba/src/lib.rs`. It names the folder in every commit, so the files pane keeps a folder closed across
    /// commits, and a comment on a folder follows it across rewrites.
    pub fn key(self) -> &'t RepoPath {
        &self.data().key
    }

    /// Returns the entries of the folder, in document order.
    pub fn entries(self) -> impl DoubleEndedIterator<Item = Node<'t, H>> + ExactSizeIterator {
        let tree = self.tree;

        self.range().map(move |index| tree.node_at(Level::Entry, index))
    }

    /// Returns the first entry of the folder.
    pub fn first(self) -> Node<'t, H> {
        self.tree.node_at(Level::Entry, self.data().entries.start)
    }

    /// Returns the folder that holds this one, if one does.
    pub fn parent(self) -> Option<Self> {
        Some(Self {
            tree: self.tree,
            index: self.data().parent?,
        })
    }

    /// Returns whether the folder holds `other`, a folder of the same tree, or is `other`.
    pub(crate) fn holds(self, other: Self) -> bool {
        let (entries, others) = (&self.data().entries, &other.data().entries);

        entries.start <= others.start && others.end <= entries.end && self.index <= other.index
    }

    /// Returns the indices of the folder's entries.
    pub(crate) fn range(self) -> Range<u32> {
        self.data().entries.clone()
    }

    pub(crate) fn index(self) -> u32 {
        self.index
    }

    pub(crate) fn tree(self) -> &'t Tree<H> {
        self.tree
    }

    fn data(self) -> &'t FolderData {
        &self.tree.nodes.folders[self.index as usize]
    }
}

impl<H> Clone for Folder<'_, H> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<H> Copy for Folder<'_, H> {}

impl<H> PartialEq for Folder<'_, H> {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.tree, other.tree) && self.index == other.index
    }
}

impl<H> std::fmt::Debug for Folder<'_, H> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Folder").field(self.key()).finish()
    }
}

/// The nodes of a tree, stored level by level in document order, so that the children of a node are a range of the
/// level below it and that a range of nodes at one level is a range of the document.
struct Nodes<H> {
    /// The links of each level, indexed by `Level as usize`.
    links: [Links; Level::COUNT],

    /// The change of each commit.
    changes: Vec<ChangeId>,

    entries: Vec<EntryKey>,

    hunk_keys: Vec<H>,

    lines: Vec<LineKey>,

    /// The number of tokens in the tree. A token has no key or parent of its own: the lines' first children tell
    /// which line it is in and its index within that line.
    token_count: u32,

    /// The folders of all commits, in document order, with each folder before the folders inside it, so that they are
    /// sorted by their first entry.
    folders: Vec<FolderData>,
}

impl<H> Nodes<H> {
    fn links(&self, level: Level) -> &Links {
        &self.links[level as usize]
    }

    fn len(&self, level: Level) -> u32 {
        match level {
            Level::Root => 1,
            Level::Token => self.token_count,
            level => u32::try_from(self.links(level).parents.len()).expect("a level has fewer than 2^32 nodes"),
        }
    }

    /// Returns the level and the index of the parent of the node `index` at `level`, or `None` for the root.
    fn parent(&self, level: Level, index: u32) -> Option<(Level, u32)> {
        let parent_level = level.parent()?;
        let parent = match level {
            // The lines' first children are sorted, and the last line whose first child is at or before the token
            // holds it, because the lines after it start after the token.
            Level::Token => {
                let first_children = &self.links(Level::Line).first_children;
                let first_line_after_token = first_children.partition_point(|&first_child| first_child <= index);
                u32::try_from(first_line_after_token - 1).expect("a level has fewer than 2^32 nodes")
            }
            level => self.links(level).parents[index as usize],
        };

        Some((parent_level, parent))
    }

    /// Returns the level and the range of indices of the children of the node `index` at `level`, or `None` for a
    /// token, which has no level below it.
    fn children(&self, level: Level, index: u32) -> Option<(Level, Range<u32>)> {
        let child_level = level.child()?;
        let first_children = &self.links(level).first_children;

        Some((
            child_level,
            first_children[index as usize]..first_children[index as usize + 1],
        ))
    }

    /// Returns the number of nodes at `target` that come before the node `index` at `level` in document order, which
    /// is the index of its first descendant at `target` if it has one. `index` may be the number of nodes at `level`,
    /// and the result is then the number of nodes at `target`.
    fn descendants_start(&self, mut level: Level, mut index: u32, target: Level) -> u32 {
        while level < target {
            index = self.links(level).first_children[index as usize];
            level = level.child().expect("a level above another one has a level below it");
        }

        index
    }

    fn add_root(&mut self) {
        self.links[Level::Root as usize].first_children.push(0);
    }

    /// Returns the index of the innermost unfinished folder, one that the builder may still add entries to. The
    /// unfinished folders hold the last entry, so they are the last folder that the builder added and the folders that
    /// hold it, as far as they are unfinished.
    fn innermost_unfinished_folder(&self) -> Option<u32> {
        let mut folder = self.folders.len().checked_sub(1)?;
        loop {
            let data = &self.folders[folder];
            if data.entries.end == UNFINISHED {
                return Some(index32(folder));
            }
            folder = data.parent? as usize;
        }
    }

    /// Ends the unfinished folders that `keeps` doesn't keep, from the innermost outwards, and returns the innermost
    /// one that it keeps.
    fn end_folders(&mut self, keeps: impl Fn(&RepoPath) -> bool) -> Option<u32> {
        let end = self.len(Level::Entry);
        let mut folder = self.innermost_unfinished_folder();
        while let Some(index) = folder {
            let data = &mut self.folders[index as usize];
            if keeps(&data.key) {
                break;
            }
            data.entries.end = end;
            folder = data.parent;
        }

        folder
    }

    /// Adds a folder that starts at the next entry, inside `parent`.
    fn start_folder(&mut self, key: RepoPath, parent: Option<u32>) -> u32 {
        let start = self.len(Level::Entry);
        self.folders.push(FolderData {
            key,
            entries: start..UNFINISHED,
            parent,
        });

        index32(self.folders.len() - 1)
    }

    /// Returns the indices of the folders whose first entry is `entry`, from the outermost.
    fn folders_starting_at(&self, entry: u32) -> Range<u32> {
        let start = self.folders.partition_point(|folder| folder.entries.start < entry);
        let end = self.folders.partition_point(|folder| folder.entries.start <= entry);

        index32(start)..index32(end)
    }

    /// Returns the index of the innermost folder that holds `entry`, if one does. The folders that hold it are the last
    /// folder that starts at or before it and the folders that hold that one, as far as they reach `entry`.
    fn innermost_folder_holding(&self, entry: u32) -> Option<u32> {
        let mut folder = self.folders_starting_at(entry).end.checked_sub(1)?;
        loop {
            let data = &self.folders[folder as usize];
            if data.entries.contains(&entry) {
                return Some(folder);
            }
            folder = data.parent?;
        }
    }

    /// Adds a node at `level` under the last node of the level above.
    fn push_links(&mut self, level: Level) {
        let parent_level = level.parent().expect("the tree has one root");
        let parent = self.len(parent_level) - 1;
        let first_child = level.child().map(|child| self.len(child));

        let links = &mut self.links[level as usize];
        links.parents.push(parent);
        links.first_children.extend(first_child);
    }

    /// Adds a line with the key `key` under the last hunk, and returns the builder of its tokens.
    fn add_line(&mut self, key: LineKey) -> LineBuilder<'_, H> {
        self.push_links(Level::Line);
        self.lines.push(key);

        LineBuilder { nodes: self }
    }
}

/// A folder: a run of the entries of one commit, which the files pane groups under one row.
#[derive(Clone)]
struct FolderData {
    /// The directory that the folder holds the files under.
    key: RepoPath,

    /// The entries of the folder, whose end is [`UNFINISHED`] while the builder may still add entries to it.
    entries: Range<u32>,

    /// The index of the folder that holds this one, if one does.
    parent: Option<u32>,
}

/// The links of the nodes of one level to their parents and children.
#[derive(Default)]
struct Links {
    /// The index of each node's parent in the level above. Empty for the root, which has no parent, and for the
    /// tokens, whose parents the lines' `first_children` tell.
    parents: Vec<u32>,

    /// The index of each node's first child in the level below, followed, once the tree is built, by the number of
    /// nodes in the level below, so that the children of node `i` are `first_children[i]..first_children[i + 1]`.
    /// Empty for the tokens, which have no children.
    first_children: Vec<u32>,
}

/// Clears `nodes` and keeps its memory for the next tree, but frees most of it when the tree used less than a quarter.
fn clear_for_reuse<T>(nodes: &mut Vec<T>) {
    let len = nodes.len();
    nodes.clear();
    if nodes.capacity() / 4 > len {
        nodes.shrink_to(len);
    }
}

/// Returns `index`, an index of a node or a folder, as the `u32` that the tree stores.
fn index32(index: usize) -> u32 {
    u32::try_from(index).expect("a level has fewer than 2^32 nodes")
}

/// The end of the entries of a folder that the builder may still add entries to.
const UNFINISHED: u32 = u32::MAX;
