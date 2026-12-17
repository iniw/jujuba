use std::{collections::HashSet, hash::Hash, iter, mem, ops::Range};

use itertools::{Either, Itertools};
use jujuba_model::{ChangeId, RepoPath};
use strum::IntoEnumIterator;

use crate::{EntryKey, Folder, Folds, Key, Level, LineKey, Node, Part, Tree};

#[cfg(test)]
mod tests;

/// Selected nodes of one [`Tree`], as positions and a [`Level`].
///
/// A position is the deepest node that the movements reached, and the level says which node around it is selected: the
/// position's ancestor at the level, or, for a position above the level, its first descendant there. Keeping both the
/// deeper position and the current level makes level changes reversible: `h` and `l` change the level and keep the
/// positions, except that `l` moves a position at the level down into the node that it selects, and `h` moves such a
/// position back up, so that `l` then `h`, and `h` then `l`, leave the selection as it was.
///
/// A selection has two positions: the anchor, where it started, and the head, which the movements move. It selects
/// the range of nodes at its level from the anchor's node to the head's. Within entries, the range at the hunk level
/// also holds the files without hunks, which count as hunks there. At the entry level, a position can be a folder,
/// which stands for its entries. The root holds the commits but is never selected.
///
/// A selection holds the indices of its nodes, so it is only valid in the tree that it was made in: the methods take
/// that tree, or a node of it, and a selection of another tree selects nothing in it. [`carry`](Self::carry) and
/// [`restore`](Self::restore) act as best-effort cursors across reloads, finding the selection's nodes in a new tree by
/// their keys.
///
/// The movements take what bounds them, a [`Within`]: they never select anything outside it, nor above its top level.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    /// The generation of the tree that the selection was made in.
    generation: u64,

    anchor: Position,
    head: Position,
    level: Level,

    /// The selected nodes, as ranges of indices at their levels, sorted by level and then by index. No two ranges at a
    /// level touch, and no node is under a node of another range. The movements select one range, from the anchor's
    /// node to the head's, and within entries, the files without hunks in it too.
    ranges: Vec<Span>,
}

impl Selection {
    /// Selects `node` alone.
    pub fn node<H>(node: Node<'_, H>) -> Self {
        Self::between(node, node)
    }

    /// Selects `part` alone: a node, or a folder with its entries.
    pub fn part<H>(part: Part<'_, H>) -> Self {
        Self::parts(part, part)
    }

    /// Selects the range from `anchor` to `head`, nodes of one tree. When they are at different levels, it selects
    /// their ancestors at the deepest level where both have one.
    pub fn between<H>(anchor: Node<'_, H>, head: Node<'_, H>) -> Self {
        Self::parts(Part::Node(anchor), Part::Node(head))
    }

    /// Selects the range from `anchor` to `head`, parts of one tree, with the nodes between them, and makes them the
    /// positions. A folder stands for its entries, and comes before them, as in the rows of the files pane, so the
    /// range from a folder holds all of the folder. When the parts are at different levels, it selects their nodes'
    /// ancestors at the deepest level where both have one.
    pub fn parts<H>(anchor: Part<'_, H>, head: Part<'_, H>) -> Self {
        let (anchor, head) = if anchor.level() == head.level() {
            (anchor, head)
        } else {
            let (anchor, head) = (anchor.node(), head.node());

            Level::iter()
                .rev()
                .filter(|&level| level <= anchor.level().min(head.level()))
                .find_map(|level| Some((Part::Node(anchor.ancestor(level)?), Part::Node(head.ancestor(level)?))))
                .expect("every node is under the root")
        };
        let (first, last) = if anchor.row_order() <= head.row_order() {
            (anchor, head)
        } else {
            (head, anchor)
        };

        Self {
            generation: head.node().tree().generation(),
            anchor: Position::of(anchor),
            head: Position::of(head),
            level: head.level(),
            ranges: vec![Span {
                level: head.level(),
                start: first.range().start,
                end: first.range().end.max(last.range().end),
                folder: match first {
                    Part::Folder(folder) => Some(folder.index()),
                    Part::Node(_) => None,
                },
            }],
        }
    }

    /// Selects the first node at the top level of `within`: its first child, or the first hunk of the entries. Returns
    /// `None` if there is none.
    pub fn first_in<H>(within: Within<'_, '_, H>) -> Option<Self> {
        let first = match within {
            Within::Node(node) => node.children().next()?,
            Within::Entries { .. } => within.edge_hunk(false)?,
        };
        let end = Position::Node(Spot::of(first));

        Some(Self::positioned_in(within, end, end, first.level()))
    }

    /// Selects the range at `level` between the parts that the positions `anchor` and `head` stand for there, and
    /// keeps the positions. When those parts are at different levels, it selects at the deepest level where both
    /// have a node, as [`parts`](Self::parts) does. When both parts are at the same level above `level`, such as
    /// files without hunks, which count as hunks within entries, the selection stays at `level`, so that a selection
    /// restored from its keys moves as the one that it came from.
    fn positioned<H>(tree: &Tree<H>, anchor: Position, head: Position, level: Level) -> Self {
        let (first, last) = (anchor.at(tree, level), head.at(tree, level));
        let range = Self::parts(first, last);

        Self {
            anchor,
            head,
            level: match first.level() == last.level() {
                true => level,
                false => range.level,
            },
            ..range
        }
    }

    /// Selects what [`positioned`](Self::positioned) selects, within `within`: at the top level of entries, the hunks
    /// of the entries between the hunks that the positions stand for, at the hunk level.
    fn positioned_in<H>(within: Within<'_, '_, H>, anchor: Position, head: Position, level: Level) -> Self {
        let tree = within.tree();
        if !matches!(within, Within::Entries { .. }) || level > Level::Hunk {
            return Self::positioned(tree, anchor, head, level);
        }

        let (first, last) = (anchor.at(tree, Level::Hunk), head.at(tree, Level::Hunk));

        Self {
            generation: tree.generation(),
            anchor,
            head,
            level: Level::Hunk,
            ranges: within.spans_between(first.node(), last.node()),
        }
    }

    /// Returns the selection of the head alone, with its position, at the same level.
    fn collapsed<H>(&self, within: Within<'_, '_, H>) -> Self {
        Self::positioned_in(within, self.head, self.head, self.level)
    }
}

impl Selection {
    /// Whether the selection was made in `tree`, so that its nodes are nodes of `tree`.
    pub fn is_in<H>(&self, tree: &Tree<H>) -> bool {
        self.generation == tree.generation()
    }

    /// Returns the level that the selection selects at. Within entries at the hunk level, a file without hunks stands
    /// as a hunk, so some selected nodes and the head can be at the entry level.
    pub fn level(&self) -> Level {
        self.level
    }

    /// Returns the selected node at the end that the movements move, or the folder's first entry when that end is a
    /// folder.
    ///
    /// # Panics
    ///
    /// If the selection wasn't made in `tree`.
    pub fn head<'t, H>(&self, tree: &'t Tree<H>) -> Node<'t, H> {
        self.head_part(tree).node()
    }

    /// Returns the selected node at the end where the selection started, or the folder's first entry when that end is
    /// a folder.
    ///
    /// # Panics
    ///
    /// If the selection wasn't made in `tree`.
    pub fn anchor<'t, H>(&self, tree: &'t Tree<H>) -> Node<'t, H> {
        self.anchor_part(tree).node()
    }

    /// Returns the selected nodes at the ends, the first and the last in document order, with the folder's first entry
    /// for an end that is a folder.
    ///
    /// # Panics
    ///
    /// If the selection wasn't made in `tree`.
    pub fn ends<'t, H>(&self, tree: &'t Tree<H>) -> (Node<'t, H>, Node<'t, H>) {
        let (anchor, head) = (self.anchor(tree), self.head(tree));

        match anchor.cmp_in_document(head).is_le() {
            true => (anchor, head),
            false => (head, anchor),
        }
    }

    /// Returns the selected part of the end that the movements move: a node, or a folder.
    ///
    /// # Panics
    ///
    /// If the selection wasn't made in `tree`.
    pub fn head_part<'t, H>(&self, tree: &'t Tree<H>) -> Part<'t, H> {
        self.check(tree);

        self.head.at(tree, self.level)
    }

    /// Returns the selected part of the end where the selection started.
    ///
    /// # Panics
    ///
    /// If the selection wasn't made in `tree`.
    pub fn anchor_part<'t, H>(&self, tree: &'t Tree<H>) -> Part<'t, H> {
        self.check(tree);

        self.anchor.at(tree, self.level)
    }

    /// Returns whether `node` is selected or under a selected node, with a binary search per level of its path.
    /// Returns `false` for a node of another tree.
    pub fn covers<H>(&self, node: Node<'_, H>) -> bool {
        node.tree().generation() == self.generation && node.path().any(|node| self.selects(node))
    }

    /// Returns whether `node` is selected, under a selected node, or holds one, with a binary search per level. Returns
    /// `false` for a node of another tree.
    pub fn meets<H>(&self, node: Node<'_, H>) -> bool {
        let holds_one = || {
            Level::iter().filter(|&level| level > node.level()).any(|level| {
                let bounds = node.bounds_at(level);
                let after = self
                    .ranges
                    .partition_point(|span| (span.level, span.end) <= (level, bounds.start));

                self.ranges
                    .get(after)
                    .is_some_and(|span| span.level == level && span.start < bounds.end)
            })
        };

        self.covers(node) || (node.tree().generation() == self.generation && holds_one())
    }

    /// Returns whether `folder` is selected: whether its commit is, or a range of entries holds all of the folder and
    /// starts before it, with it, or with a folder that holds it. A folder that starts with a selected entry but holds
    /// more entries isn't selected, nor is a folder that holds the folder that a range starts with. Returns `false` for
    /// a folder of another tree.
    pub fn selects_folder<H>(&self, folder: Folder<'_, H>) -> bool {
        let tree = folder.tree();
        if tree.generation() != self.generation {
            return false;
        }
        if folder
            .first()
            .path()
            .any(|node| node.level() < Level::Entry && self.selects(node))
        {
            return true;
        }

        let entries = folder.range();
        let after = self
            .ranges
            .partition_point(|span| (span.level, span.end) <= (Level::Entry, entries.start));

        self.ranges.get(after).is_some_and(|span| {
            span.level == Level::Entry
                && span.start <= entries.start
                && entries.end <= span.end
                && (span.start < entries.start || span.folder.is_some_and(|start| tree.folder_at(start).holds(folder)))
        })
    }

    /// Returns the number of selected nodes, in time proportional to the number of spans.
    pub fn count(&self) -> usize {
        self.ranges.iter().map(|span| (span.end - span.start) as usize).sum()
    }

    /// Returns the selected nodes, level by level, and in document order within a level.
    ///
    /// # Panics
    ///
    /// If the selection wasn't made in `tree`.
    pub fn nodes<'t, H>(&self, tree: &'t Tree<H>) -> impl Iterator<Item = Node<'t, H>> {
        self.check(tree);

        self.ranges
            .iter()
            .flat_map(move |span| tree.nodes_in(span.level, span.start..span.end))
    }

    /// Returns the nodes at `level` under the selected nodes, or, when `level` is above a selected node, the node that
    /// holds it, each once and in document order. An action that works at one level, such as marking hunks reviewed,
    /// acts on all of them.
    ///
    /// # Panics
    ///
    /// If the selection wasn't made in `tree`.
    pub fn at<'t, H>(&self, tree: &'t Tree<H>, level: Level) -> impl Iterator<Item = Node<'t, H>> {
        self.check(tree);
        let span_nodes = move |span: &Span| {
            tree.nodes_in(span.level, span.start..span.end)
                .flat_map(move |node| tree.nodes_in(level, node.bounds_at(level)))
        };

        let nodes = if self.ranges.len() <= 1 {
            Either::Left(self.ranges.first().into_iter().flat_map(span_nodes))
        } else {
            Either::Right(
                self.ranges
                    .iter()
                    .map(span_nodes)
                    .kmerge_by(|a, b| a.index() < b.index()),
            )
        };

        nodes.dedup_by(|a, b| a.index() == b.index())
    }

    /// Returns the runs of nodes at `level` that hold a selected node or are under one, in document order, each as its
    /// first and its last node. Nodes that follow each other at `level` form one run. It takes time in proportion to
    /// the number of ranges rather than of nodes.
    ///
    /// # Panics
    ///
    /// If the selection wasn't made in `tree`.
    pub fn runs_at<'t, H>(&self, tree: &'t Tree<H>, level: Level) -> impl Iterator<Item = [Node<'t, H>; 2]> {
        self.check(tree);
        let span_run = move |span: &Span| {
            let first = tree.node_at(span.level, span.start).bounds_at(level);
            let last = tree.node_at(span.level, span.end - 1).bounds_at(level);

            first.start..last.end
        };

        let runs = if self.ranges.len() <= 1 {
            Either::Left(
                self.ranges
                    .first()
                    .map(span_run)
                    .filter(|run| !run.is_empty())
                    .into_iter(),
            )
        } else {
            let mut runs = self
                .ranges
                .iter()
                .map(span_run)
                .filter(|run| !run.is_empty())
                .collect_vec();
            // The ranges are in order within each level, but those of different levels can interleave.
            runs.sort_unstable_by_key(|run| run.start);

            Either::Right(runs.into_iter().coalesce(|run, next| match next.start <= run.end {
                true => Ok(run.start..run.end.max(next.end)),
                false => Err((run, next)),
            }))
        };

        runs.map(move |run| [tree.node_at(level, run.start), tree.node_at(level, run.end - 1)])
    }

    /// Moves the selection within `within`, which holds it, and returns what the movement did. `folds` gives the rows
    /// that the movements go through at the entry level.
    ///
    /// A movement within a level first collapses the selection to its head, with the head's position, unless it
    /// extends the selection. A movement between levels keeps both ends, so a range stays a range at the new level.
    pub fn go<H>(&mut self, within: Within<'_, '_, H>, folds: &Folds, movement: Movement, extending: bool) -> Moved {
        let tree = within.tree();
        let before = self.clone();
        let changes_level = matches!(movement, Movement::Parent | Movement::Child | Movement::Position);

        if !changes_level && !extending {
            *self = self.collapsed(within);
        }

        let head = self.head(tree);
        let top = within.top();
        let first_or_last = |last: bool| match self.level <= top {
            true => within.edge(folds, last),
            false => head.parent()?.edge_child(folds, last),
        };
        let target = match movement {
            Movement::Next | Movement::Previous => {
                let wrapped = self.go_within_parent(within, folds, movement == Movement::Next, extending);
                return match wrapped {
                    true => Moved::Wrapped,
                    false => Moved::from_changed(*self != before),
                };
            }
            Movement::First => first_or_last(false).map(|part| self.with_head(within, part, extending)),
            Movement::Last => first_or_last(true).map(|part| self.with_head(within, part, extending)),
            Movement::Parent => (self.level > top).then(|| {
                let level = head.parent().map_or(top, |parent| parent.level().max(top));
                let lifted = |end: Position| end.lifted(tree, self.level, level);

                Self::positioned_in(within, lifted(self.anchor), lifted(self.head), level)
            }),
            Movement::Child => {
                let position = self.head.part(tree).node();
                let child = match position.level() > self.level {
                    true => position.path().find(|node| node.level() > self.level),
                    false => head.children().next(),
                };
                child.map(|child| {
                    let level = child.level();
                    let entered = |end: Position| end.entered(tree, self.level, level);

                    Self::positioned_in(within, entered(self.anchor), entered(self.head), level)
                })
            }
            Movement::Position => {
                let deepest = self.head.part(tree).level();

                (deepest > self.level).then(|| self.at_level(within, deepest))
            }
        };
        if let Some(target) = target {
            *self = target;
        }

        Moved::from_changed(*self != before)
    }

    /// Moves the head to `target` within `within`, and unless `extending`, the anchor with it, and returns whether the
    /// selection changed. The selection keeps its level. A target below that level moves the head to the target's
    /// ancestor at that level. A target above that level moves the head to the target's last node at that level when
    /// the target comes after the anchor, and to the target's first node otherwise. A folder is a target at the entry
    /// level. Ignores a part of another tree.
    pub fn go_to<H>(&mut self, within: Within<'_, '_, H>, target: Part<'_, H>, extending: bool) -> bool {
        let tree = target.node().tree();
        if !self.is_in(tree) {
            return false;
        }

        let anchor = self.anchor_part(tree);
        let level = anchor.level();
        if let Part::Folder(_) = target
            && level == Level::Entry
        {
            let moved = self.with_head(within, target, extending);
            return mem::replace(self, moved) != *self;
        }

        let target = target.node();
        let at_level = match within {
            // A file without hunks counts as one there.
            Within::Entries { .. } if level <= Level::Hunk => {
                target.ancestor(Level::Hunk).or_else(|| target.ancestor(Level::Entry))
            }
            _ => target.ancestor(level),
        };

        let head = at_level.unwrap_or_else(|| {
            let bounds = target.bounds_at(level);
            let head = if anchor.node().index() < bounds.start {
                tree.nodes_in(level, 0..bounds.end).next_back()
            } else {
                tree.nodes_in(level, bounds.start..tree.len(level)).next()
            };

            head.expect("the anchor is in the range that was searched")
        });

        let moved = self.with_head(within, Part::Node(head), extending);

        mem::replace(self, moved) != *self
    }

    /// Selects every node at the head's level within the head's parent, as `ggvge` would, which at the entry level are
    /// the rows of `folds` from the first to the last, and at the top level of `within` all of it. Returns whether the
    /// selection changed.
    pub fn select_level<H>(&mut self, within: Within<'_, '_, H>, folds: &Folds) -> bool {
        let edge = |last: bool| match self.level <= within.top() {
            true => within.edge(folds, last),
            false => self.head_part(within.tree()).node().parent()?.edge_child(folds, last),
        };
        let (Some(first), Some(last)) = (edge(false), edge(true)) else {
            return false;
        };
        let selection = match within {
            Within::Node(_) => Self::parts(first, last),
            Within::Entries { .. } => Self::positioned_in(within, Position::of(first), Position::of(last), self.level),
        };

        mem::replace(self, selection) != *self
    }

    /// Whether `node` is in one of the ranges, rather than under a node of one of them.
    fn selects<H>(&self, node: Node<'_, H>) -> bool {
        let (level, index) = (node.level(), node.index());
        let after = self
            .ranges
            .partition_point(|span| (span.level, span.end) <= (level, index));

        self.ranges
            .get(after)
            .is_some_and(|span| span.level == level && span.start <= index)
    }

    fn check<H>(&self, tree: &Tree<H>) {
        assert!(
            self.is_in(tree),
            "a selection is only valid in the tree that it was made in"
        );
    }

    /// Moves the head to its next sibling if `forward`, or else to its previous one. At the entry level, the sibling is
    /// the next or previous row of `folds`, and at the top level of entries, the next or previous hunk of all of them.
    /// From the last of its parent's children, the head goes around to the first, and from the first to the last,
    /// unless `extending`, which stops it at the end. Returns whether it went around.
    fn go_within_parent<H>(
        &mut self,
        within: Within<'_, '_, H>,
        folds: &Folds,
        forward: bool,
        extending: bool,
    ) -> bool {
        let tree = within.tree();
        let head = self.head_part(tree);
        let is_top = self.level <= within.top();
        let sibling = match within {
            Within::Entries { .. } if is_top => within.hunk_after(head.node(), forward).map(Part::Node),
            _ if head.level() == Level::Entry => match forward {
                true => folds.next_row(head),
                false => folds.previous_row(head),
            },
            _ => {
                let index = match forward {
                    true => head.node().index_in_parent().checked_add(1),
                    false => head.node().index_in_parent().checked_sub(1),
                };
                index
                    .and_then(|index| head.node().parent()?.child(index))
                    .map(Part::Node)
            }
        };
        let (target, wraps) = match sibling {
            Some(sibling) => (Some(sibling), false),
            None if extending => (None, false),
            None if is_top => (within.edge(folds, !forward), true),
            None => (
                head.node()
                    .parent()
                    .and_then(|parent| parent.edge_child(folds, !forward)),
                true,
            ),
        };
        if let Some(target) = target {
            *self = self.with_head(within, target, extending);
        }

        wraps
    }

    /// Returns the selection after moving its head to `head`, which is at the selection's level, and makes `head` the
    /// head's position.
    fn with_head<H>(&self, within: Within<'_, '_, H>, head: Part<'_, H>, extending: bool) -> Self {
        match (extending, within) {
            (false, Within::Node(_)) => Self::part(head),
            (false, Within::Entries { .. }) => {
                Self::positioned_in(within, Position::of(head), Position::of(head), self.level)
            }
            (true, _) => Self::positioned_in(within, self.anchor, Position::of(head), self.level),
        }
    }

    /// Returns the selection at `level` with the same positions.
    fn at_level<H>(&self, within: Within<'_, '_, H>, level: Level) -> Self {
        Self::positioned_in(within, self.anchor, self.head, level)
    }
}

impl Selection {
    /// Returns the selection in terms of the keys of its nodes.
    ///
    /// # Panics
    ///
    /// If the selection wasn't made in `tree`.
    pub fn keys<H: Clone>(&self, tree: &Tree<H>) -> SelectionKeys<H> {
        // A multi-entry span of hunkless files at `Level::Hunk` must carry its range so `found` can expand each file
        // into its hunks when diffs arrive, rather than collapsing to `positioned(anchor, head)` and downgrading
        // `level` or dropping trailing hunks.
        let multi_entry_hunkless = self.level == Level::Hunk
            && self
                .ranges
                .first()
                .is_some_and(|span| span.level == Level::Entry && span.end - span.start > 1);
        let ranges = match self.ranges.len() > 1 || multi_entry_hunkless {
            false => Vec::new(),
            true => self
                .ranges
                .iter()
                .map(|span| {
                    let first = match span.folder {
                        Some(folder) => Part::Folder(tree.folder_at(folder)),
                        None => Part::Node(tree.node_at(span.level, span.start)),
                    };
                    [
                        Step::path_to(first).collect(),
                        Step::path(tree.node_at(span.level, span.end - 1)).collect(),
                    ]
                })
                .collect(),
        };

        SelectionKeys {
            anchor: Step::path_to(self.anchor.part(tree)).collect(),
            head: Step::path_to(self.head.part(tree)).collect(),
            level: self.level,
            ranges,
        }
    }

    /// Selects the nodes of `tree` that have `keys`, and returns whether it found each end.
    ///
    /// Under a hunk that it found by its key, it takes the line at its stored index. Where a hunk's key no longer
    /// exists, which happens when the agent rewrites the hunk, it takes the hunk at the same index, then looks for the
    /// line of the next step by its key in that hunk, and then in the rest of the file. Otherwise, where a hunk, line
    /// or token no longer exists, it takes the child at the same index of the same parent, or the last child when the
    /// parent has fewer. Where a commit or file no longer exists, or where a node lost its children, it takes the
    /// nearest node at the level of the path's last step in document order: the first one after the missing node, or
    /// else the last one before it. It looks within the deepest node that it found and that still has nodes at that
    /// level, so a hunk of a file that lost all its hunks leads to a hunk of another file of the same commit. Any keys
    /// lead to a selection, even keys whose steps skip a level or are out of order.
    pub fn restore<H: Clone + Eq + Hash>(tree: &Tree<H>, keys: &SelectionKeys<H>) -> (Self, Restored) {
        Self::found(tree, keys, None)
    }

    /// Finds the selection, made in `old`, in `new`, such as the tree that a reload builds, and returns it with what it
    /// found.
    ///
    /// It finds the nodes as [`restore`](Self::restore) does, except where a commit, a file or a hunk no longer
    /// exists. The old tree tells which nodes were next to the missing one, so it looks for the nearest of them that
    /// still exists and takes the node next to it. That is right even when nodes appeared or disappeared before the
    /// missing one, where the index is not.
    ///
    /// # Panics
    ///
    /// If the selection wasn't made in `old`.
    pub fn carry<H: Clone + Eq + Hash>(&self, old: &Tree<H>, new: &Tree<H>) -> (Self, Restored) {
        Self::found(new, &self.keys(old), Some((old, self)))
    }

    /// Returns the selection of `keys` in `tree`, with what it found. `old` is the tree that the keys came from
    /// with the selection there, when the caller has them.
    fn found<H: Clone + Eq + Hash>(
        tree: &Tree<H>,
        keys: &SelectionKeys<H>,
        old: Option<(&Tree<H>, &Self)>,
    ) -> (Self, Restored) {
        let old_node = |end: fn(&Self) -> Position| old.map(|(old, selection)| end(selection).part(old).node());
        let (head, head_found) = tree.find_part(&keys.head, old_node(|selection| selection.head));
        let (anchor, anchor_found) = if keys.anchor == keys.head {
            (head, head_found)
        } else {
            tree.find_part(&keys.anchor, old_node(|selection| selection.anchor))
        };
        let restored = Restored {
            anchor_found,
            head_found,
        };
        if keys.ranges.is_empty() {
            return (
                Self::positioned(tree, Position::of(anchor), Position::of(head), keys.level),
                restored,
            );
        }

        let old_spans = old.map(|(old, selection)| (old, &selection.ranges));
        let mut ranges = Vec::with_capacity(keys.ranges.len());
        let mut unfound_entries = Vec::new();

        for (index, [first, last]) in keys.ranges.iter().enumerate() {
            let old_end = |end: fn(&Span) -> u32| {
                let (old, spans) = old_spans?;
                let span = spans.get(index)?;

                Some(
                    Spot {
                        level: span.level,
                        index: end(span),
                    }
                    .node(old),
                )
            };
            let (first, first_found) = tree.find_part(first, old_end(|span| span.start));
            let (last, last_found) = tree.find_part(last, old_end(|span| span.end - 1));
            // A range that starts with a folder holds the folder.
            let [span] = Self::parts(first, last).ranges[..] else {
                unreachable!("a range of parts has one span")
            };

            // A hunkless file restored at `Level::Entry` inside a hunk-level selection expands to its hunks once its
            // diff arrives, keeping spans disjoint and `count()` equal to the selected hunks.
            if keys.level == Level::Hunk && span.level == Level::Entry {
                if !first_found && !last_found && span.end - span.start == 1 {
                    unfound_entries.push(span.start);
                } else {
                    for entry in tree.nodes_in(Level::Entry, span.start..span.end) {
                        let hunks = entry.bounds_at(Level::Hunk);

                        if hunks.is_empty() {
                            ranges.push(Span {
                                level: Level::Entry,
                                start: entry.index(),
                                end: entry.index() + 1,
                                folder: None,
                            });
                        } else {
                            ranges.push(Span {
                                level: Level::Hunk,
                                start: hunks.start,
                                end: hunks.end,
                                folder: None,
                            });
                        }
                    }
                }
            } else {
                ranges.push(span);
            }
        }
        for entry_index in unfound_entries {
            let hunks = tree.node_at(Level::Entry, entry_index).bounds_at(Level::Hunk);
            if hunks.is_empty() {
                ranges.push(Span {
                    level: Level::Entry,
                    start: entry_index,
                    end: entry_index + 1,
                    folder: None,
                });
            } else if !ranges
                .iter()
                .any(|span| span.level == Level::Hunk && span.start < hunks.end && hunks.start < span.end)
            {
                ranges.push(Span {
                    level: Level::Hunk,
                    start: hunks.start,
                    end: hunks.start + 1,
                    folder: None,
                });
            }
        }
        ranges.sort_unstable_by_key(|span| (span.level, span.start));
        ranges.dedup_by(|span, previous| {
            let joins = span.level == previous.level && span.start <= previous.end;

            if joins {
                previous.end = previous.end.max(span.end);
            }

            joins
        });

        let (anchor, head) = match keys.level == Level::Hunk {
            true => Self::expand_hunk_ends(tree, old, &ranges, anchor, head),
            false => (anchor, head),
        };

        let selection = Self {
            generation: tree.generation(),
            anchor: Position::of(anchor),
            head: Position::of(head),
            level: keys.level,
            ranges,
        };

        (selection, restored)
    }

    /// Moves any `Level::Entry` endpoint of a restored `Level::Hunk` selection to the first or last selected hunk of
    /// that entry once its diff arrives, matching the expanded `ranges` and preserving document order.
    fn expand_hunk_ends<'t, H>(
        tree: &'t Tree<H>,
        old: Option<(&Tree<H>, &Self)>,
        ranges: &[Span],
        anchor: Part<'t, H>,
        head: Part<'t, H>,
    ) -> (Part<'t, H>, Part<'t, H>) {
        let selected_hunks = |entry: Node<'t, H>| {
            let hunks = entry.bounds_at(Level::Hunk);
            if hunks.is_empty() {
                return None;
            }
            let (mut start, mut end) = (u32::MAX, 0);
            for span in ranges {
                if span.level == Level::Hunk {
                    let lo = span.start.max(hunks.start);
                    let hi = span.end.min(hunks.end);
                    if lo < hi {
                        start = start.min(lo);
                        end = end.max(hi);
                    }
                }
            }

            (start < end).then_some(start..end)
        };
        let anchor_first = match old {
            Some((old, selection)) => selection.anchor(old).cmp_in_document(selection.head(old)).is_le(),
            None => {
                let entry_of = |part: Part<'_, H>| part.node().ancestor(Level::Entry).map(Node::index);
                match (anchor.level(), head.level()) {
                    (Level::Entry, level) if level > Level::Entry && entry_of(anchor) == entry_of(head) => {
                        let start = selected_hunks(anchor.node()).map_or(0, |hunks| hunks.start);
                        head.node()
                            .ancestor(Level::Hunk)
                            .is_none_or(|hunk| hunk.index() > start)
                    }
                    (level, Level::Entry) if level > Level::Entry && entry_of(anchor) == entry_of(head) => {
                        let start = selected_hunks(head.node()).map_or(0, |hunks| hunks.start);
                        anchor
                            .node()
                            .ancestor(Level::Hunk)
                            .is_none_or(|hunk| hunk.index() == start)
                    }
                    _ => anchor.node().cmp_in_document(head.node()).is_le(),
                }
            }
        };
        let expand = |part: Part<'t, H>, trailing: bool| {
            if part.level() != Level::Entry {
                return part;
            }
            let Some(hunks) = selected_hunks(part.node()) else {
                return part;
            };
            let index = match trailing {
                true => hunks.end - 1,
                false => hunks.start,
            };

            Part::Node(tree.node_at(Level::Hunk, index))
        };

        (expand(anchor, !anchor_first), expand(head, anchor_first))
    }
}

/// What the movements of a selection stay within. They select nothing outside it, and they never go above its top
/// level.
pub enum Within<'s, 't, H> {
    /// A node and what is under it. The top level is the level of its children.
    Node(Node<'t, H>),

    /// The entries that `entries`, a selection of `tree` at the entry level, selects, and what is under them. The top
    /// level is the hunk level, where the movements go through the hunks of all the entries in document order, from
    /// the last hunk of an entry to the first hunk of the next, and a file without hunks, such as one whose diff isn't
    /// ready, counts as one hunk.
    Entries { tree: &'t Tree<H>, entries: &'s Selection },
}

impl<'t, H> Within<'_, 't, H> {
    /// The tree of what the movements stay within.
    pub fn tree(self) -> &'t Tree<H> {
        match self {
            Self::Node(node) => node.tree(),
            Self::Entries { tree, .. } => tree,
        }
    }

    /// Returns the nodes at `level` within that come before `node` and aren't under it, in document order.
    pub fn nodes_before(self, node: Node<'t, H>, level: Level) -> impl DoubleEndedIterator<Item = Node<'t, H>> {
        let end = node.bounds_at(level).start;

        self.nodes_in(level, move |run| run.start..run.end.min(end))
    }

    /// Returns the nodes at `level` within that come after `node` and aren't under it, in document order.
    pub fn nodes_after(self, node: Node<'t, H>, level: Level) -> impl DoubleEndedIterator<Item = Node<'t, H>> {
        let start = node.bounds_at(level).end;

        self.nodes_in(level, move |run| run.start.max(start)..run.end)
    }

    /// Returns the nodes at `level` within, in document order, of the runs of their indices that `clip` cuts.
    fn nodes_in(
        self,
        level: Level,
        clip: impl Fn(Range<u32>) -> Range<u32>,
    ) -> impl DoubleEndedIterator<Item = Node<'t, H>> {
        let tree = self.tree();
        let runs = match self {
            Self::Node(node) => Either::Left((level >= node.level()).then(|| node.bounds_at(level)).into_iter()),
            Self::Entries { tree, entries } => Either::Right(
                entries
                    .runs_at(tree, level)
                    .map(|[first, last]| first.index()..last.index() + 1),
            ),
        };

        // The runs are few, and collecting them makes the nodes double-ended.
        let runs = runs.map(clip).filter(|run| !run.is_empty()).collect_vec();

        runs.into_iter().flat_map(move |run| tree.nodes_in(level, run))
    }

    /// The top level, the highest that the movements select.
    fn top(self) -> Level {
        match self {
            Self::Node(node) => node.level().child().unwrap_or(Level::Token),
            Self::Entries { .. } => Level::Hunk,
        }
    }

    /// The first or, if `last`, the last part at the top level: a child of the node, which for a commit is a row of
    /// `folds`, or the first or the last hunk of the entries.
    fn edge(self, folds: &Folds, last: bool) -> Option<Part<'t, H>> {
        match self {
            Self::Node(node) => node.edge_child(folds, last),
            Self::Entries { .. } => self.edge_hunk(last).map(Part::Node),
        }
    }

    /// The first or, if `last`, the last hunk of [`Within::Entries`].
    fn edge_hunk(self, last: bool) -> Option<Node<'t, H>> {
        let Self::Entries { tree, entries } = self else {
            return None;
        };

        let mut runs = entries.runs_at(tree, Level::Entry);
        let entry = match last {
            false => runs.next().map(|[first, _]| first),
            true => runs.last().map(|[_, last]| last),
        }?;

        Some(entry.edge_hunk(last))
    }

    /// The hunk of [`Within::Entries`] after `hunk`, or before it if not `forward`, or `None` at the end. `hunk` is a
    /// hunk, or an entry that counts as one.
    fn hunk_after(self, hunk: Node<'t, H>, forward: bool) -> Option<Node<'t, H>> {
        let Self::Entries { tree, entries } = self else {
            return None;
        };

        if hunk.level() == Level::Hunk {
            let sibling = match forward {
                true => hunk.index_in_parent().checked_add(1),
                false => hunk.index_in_parent().checked_sub(1),
            };
            if let Some(sibling) = sibling.and_then(|index| hunk.parent()?.child(index)) {
                return Some(sibling);
            }
        }

        let entry = hunk.ancestor(Level::Entry)?.index();
        let mut runs = entries.runs_at(tree, Level::Entry);
        let next = match forward {
            true => runs.find_map(|[first, last]| (last.index() > entry).then(|| first.index().max(entry + 1))),
            // The runs are in document order, so the last one that starts before the entry is the nearest.
            false => runs
                .take_while(|[first, _]| first.index() < entry)
                .last()
                .map(|[_, last]| last.index().min(entry - 1)),
        }?;

        Some(tree.node_at(Level::Entry, next).edge_hunk(!forward))
    }

    /// The spans of the hunks of [`Within::Entries`] from `a` to `b`, each a hunk or a file that counts as one, in
    /// the order of the spans of a selection: the files without hunks before the hunks. It takes time in proportion
    /// to the number of entries between them rather than of hunks, because the hunks of the entries that follow each
    /// other follow each other too.
    fn spans_between(self, a: Node<'t, H>, b: Node<'t, H>) -> Vec<Span> {
        let Self::Entries { tree, entries } = self else {
            return Vec::new();
        };

        let entry_of = |node: Node<'_, H>| node.ancestor(Level::Entry).map_or(0, Node::index);
        let order = |node: Node<'_, H>| (entry_of(node), node.level(), node.index());
        let (first, last) = if order(a) <= order(b) { (a, b) } else { (b, a) };

        let mut wholes: Vec<Span> = Vec::new();
        let mut hunks: Vec<Span> = Vec::new();
        let between = entries.runs_at(tree, Level::Entry).flat_map(|[run_first, run_last]| {
            let start = run_first.index().max(entry_of(first));
            let end = run_last.index().min(entry_of(last)) + 1;

            tree.nodes_in(Level::Entry, start..end.max(start))
        });

        for entry in between {
            let (spans, level, range) = match (entry.children().next(), entry.children().next_back()) {
                (Some(first_hunk), Some(last_hunk)) if first_hunk.level() == Level::Hunk => {
                    // The ends cut the hunks of their own entries.
                    let start = match first.level() == Level::Hunk && entry_of(first) == entry.index() {
                        true => first.index(),
                        false => first_hunk.index(),
                    };

                    let end = match last.level() == Level::Hunk && entry_of(last) == entry.index() {
                        true => last.index(),
                        false => last_hunk.index(),
                    };
                    (&mut hunks, Level::Hunk, start..end + 1)
                }
                _ => (&mut wholes, Level::Entry, entry.index()..entry.index() + 1),
            };
            match spans.last_mut() {
                Some(span) if span.end == range.start => span.end = range.end,
                _ => spans.push(Span {
                    level,
                    start: range.start,
                    end: range.end,
                    folder: None,
                }),
            }
        }

        wholes.extend(hunks);

        wholes
    }
}

impl<H> Clone for Within<'_, '_, H> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<H> Copy for Within<'_, '_, H> {}

/// A movement of the selection, which works the same at every level.
///
/// At the entry level, the movements within the commit go through the rows of the files pane, which [`Folds`] gives:
/// a folder before what it holds, and a closed folder as one row. At the top level of what the movement stays
/// [`Within`], the head's parent is all of it, so that within entries, the movements go from one entry's hunks to the
/// next entry's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Movement {
    /// To the next node within the head's parent, and from its last child around to its first. While extending, it
    /// stops at the last child. The head's position becomes that node.
    Next,

    /// To the previous node within the head's parent, and from its first child around to its last. While extending,
    /// it stops at the first child. The head's position becomes that node.
    Previous,

    /// To the level of the head's parent, which selects the nodes there that hold the positions. The positions stay, so
    /// that [`Child`](Self::Child) comes back to the same nodes, except that a position that `Child`
    /// would select from its parent anyway moves up to the parent, so that `Child` then `Parent` also leaves the
    /// selection as it was. It does nothing at the top level of what the movement stays [`Within`].
    Parent,

    /// To the level below, which selects the node there that holds each position, or else the first node under the
    /// position, which becomes the position: from a file whose position is the file, its first hunk, and from a folder,
    /// the first child of its first entry. It does nothing on a node without children.
    Child,

    /// To the level of the head's position, which [`Child`](Self::Child) repeated would reach.
    Position,

    /// To the first node at the same level within the head's parent.
    First,

    /// To the last node at the same level within the head's parent.
    Last,
}

/// What a movement did to the selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moved {
    Unchanged,
    Changed,

    /// The selection went around the end of its parent's children, from the last to the first or the other way, which
    /// leads back to the head when it is the only child.
    Wrapped,
}

impl Moved {
    fn from_changed(changed: bool) -> Self {
        if changed { Self::Changed } else { Self::Unchanged }
    }
}

/// A selection in terms of the keys of its positions and its level, which [`Selection::restore`] finds in another tree,
/// such as the one that a reload builds.
///
/// The app can store a selection's keys, or build them to select a node that it knows by its keys, such as the lines
/// of a comment. A path may leave out a level, such as the hunk of a comment's line: [`Selection::restore`] then looks
/// for the next step's key among all the descendants of the last node that it found. When no line has the key of a
/// line step without an index, it takes the line with the nearest number on the same side.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionKeys<H> {
    /// The path from the root to the anchor's position, without the root.
    pub anchor: Vec<Step<H>>,

    /// The path from the root to the head's position, without the root.
    pub head: Vec<Step<H>>,

    /// The level that the selection selects at, which may be above the ends of the paths.
    pub level: Level,

    /// The paths to the first and the last node of each range of a selection of nodes at several levels, such as a
    /// range of hunks within entries that crosses a file without hunks, or nothing for the one range at `level` from
    /// the anchor to the head.
    pub ranges: Vec<[Vec<Step<H>>; 2]>,
}

/// One step of a path from the root to a node or a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step<H> {
    pub key: OwnedKey<H>,

    /// The node's index among its parent's children, or `None` for a step that the caller built from the key alone.
    /// [`Selection::restore`] looks there first, and takes the child at that index when the key is the key of a hunk
    /// or a line and no child has it. Under a hunk that it found by its key, which hashes the hunk's rows, it takes the
    /// line at that index without looking at the line's key, because the rows are the same but their numbers change
    /// when lines appear or disappear above the hunk. For a token, it equals the key. For a folder, it is the index of
    /// its first entry, which a restore takes when the folder is gone.
    pub index_in_parent: Option<usize>,
}

impl<H: Clone> Step<H> {
    /// Returns the path from the root to `part`, without the root: the path to a node, or to a folder's commit followed
    /// by the folder.
    pub fn path_to(part: Part<'_, H>) -> impl Iterator<Item = Self> {
        match part {
            Part::Node(node) => Either::Left(Self::path(node)),
            Part::Folder(folder) => {
                let first = folder.first();
                let parent = first.parent().expect("an entry is in a commit");
                let step = Self {
                    key: OwnedKey::Folder(folder.key().clone()),
                    index_in_parent: Some(first.index_in_parent()),
                };

                Either::Right(Self::path(parent).chain(iter::once(step)))
            }
        }
    }

    /// Returns the path from the root to `node`, without the root, which [`Tree::find`] finds in another tree.
    pub fn path(node: Node<'_, H>) -> impl Iterator<Item = Self> {
        node.path().filter_map(|node| {
            let key = match node.key() {
                Key::Root => return None,
                Key::Commit(change) => OwnedKey::Commit(change.clone()),
                Key::Entry(entry) => OwnedKey::Entry(entry.clone()),
                Key::Hunk(hunk) => OwnedKey::Hunk(hunk.clone()),
                Key::Line(line) => OwnedKey::Line(line),
                Key::Token(index) => OwnedKey::Token(index),
            };

            Some(Self {
                key,
                index_in_parent: Some(node.index_in_parent()),
            })
        })
    }
}

/// A key that owns its data, so that it can outlive the tree. The root has no such key, because a path starts below
/// the root.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum OwnedKey<H> {
    Commit(ChangeId),
    Entry(EntryKey),
    Hunk(H),
    Line(LineKey),

    /// The index of the token within its line.
    Token(usize),

    /// A folder of the commit's entries, by its directory, which comes last in a path, because it can be an end of a
    /// selection but isn't a node.
    Folder(RepoPath),
}

impl<H> OwnedKey<H> {
    /// Returns the level of the nodes that have this kind of key.
    pub fn level(&self) -> Level {
        match self {
            Self::Commit(_) => Level::Commit,
            Self::Entry(_) | Self::Folder(_) => Level::Entry,
            Self::Hunk(_) => Level::Hunk,
            Self::Line(_) => Level::Line,
            Self::Token(_) => Level::Token,
        }
    }

    /// Returns the line among `lines` on the side of this key, a line's key, whose number is nearest to the key's, the
    /// first one on a tie. Returns `None` when this isn't a line's key, or no line is on its side.
    fn nearest_line<'t>(&self, lines: impl Iterator<Item = Node<'t, H>>) -> Option<Node<'t, H>> {
        let Self::Line(key) = self else {
            return None;
        };

        lines
            .filter_map(|line| match line.key() {
                Key::Line(line_key) if line_key.side == key.side => {
                    Some((line_key.number.get().abs_diff(key.number.get()), line))
                }
                _ => None,
            })
            .min_by_key(|&(distance, _)| distance)
            .map(|(_, line)| line)
    }
}

impl<H: PartialEq> OwnedKey<H> {
    fn matches(&self, key: Key<'_, H>) -> bool {
        match (self, key) {
            (Self::Commit(owned), Key::Commit(key)) => owned == key,
            (Self::Entry(owned), Key::Entry(key)) => owned == key,
            (Self::Hunk(owned), Key::Hunk(key)) => owned == key,
            (Self::Line(owned), Key::Line(key)) => *owned == key,
            (Self::Token(owned), Key::Token(key)) => *owned == key,
            // A folder is no node, so no node's key is a folder's.
            _ => false,
        }
    }
}

/// What [`Selection::restore`] and [`Selection::carry`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Restored {
    /// Whether every step of the anchor's path led to a node with the step's key. When it is `false`, the anchor is
    /// the nearest node that the restore found instead, for example because the lines of a comment are gone, or
    /// because the hunks of a file haven't arrived yet, and the caller can restore the keys again later.
    pub anchor_found: bool,

    /// Whether every step of the head's path led to a node with the step's key, as for the anchor.
    pub head_found: bool,
}

impl<H: Clone + Eq + Hash> Tree<H> {
    /// Returns the node at the end of `path`, or the nearest one that exists, as [`Selection::restore`] finds the nodes
    /// of a selection's keys.
    pub fn find(&self, path: &[Step<H>]) -> Node<'_, H> {
        self.find_part(path, None).0.node()
    }

    /// Returns the node or the folder at the end of `path`, or the nearest node at the same level, and whether every
    /// step led to a node or a folder with its key. `old` is the node at the end of `path` in the tree that the path
    /// came from, if the caller has that tree.
    fn find_part(&self, path: &[Step<H>], old: Option<Node<'_, H>>) -> (Part<'_, H>, bool) {
        let root = self.root();
        let Some(level) = path.last().map(|step| step.key.level()) else {
            return (Part::Node(root), true);
        };

        let mut node = root;
        let mut found = true;
        // Whether `node` is a hunk that has the key of its step, and so the same rows as the hunk of the path.
        let mut same_hunk = false;
        let mut steps = path.iter().peekable();
        while let Some(step) = steps.next() {
            let step_level = step.key.level();
            // A node without children lost them in the reload. A step above the children's level is only in a path
            // that the caller built out of order.
            let Some(child_level) = node
                .children()
                .next()
                .map(Node::level)
                .filter(|&child| child <= step_level)
            else {
                return (Part::Node(node.nearest(node.bounds_at(level).start, level)), false);
            };

            // A folder is the last step, among the folders of the commit. Where it is gone, its first entry's index
            // finds the entry that took its place.
            if let OwnedKey::Folder(key) = &step.key {
                return match node.folders().find(|folder| folder.key() == key) {
                    Some(folder) => (Part::Folder(folder), found),
                    None => (
                        Part::Node(node.child_at_or_last(step.index_in_parent.unwrap_or(0))),
                        false,
                    ),
                };
            }

            // A path that the caller built may leave out a level, such as the hunk of a comment's line.
            if child_level < step_level {
                match node
                    .descendants(step_level)
                    .find(|descendant| step.key.matches(descendant.key()))
                {
                    Some(descendant) => node = descendant,
                    None => {
                        let line = step.key.nearest_line(node.descendants(step_level));
                        return (
                            Part::Node(line.unwrap_or_else(|| node.nearest(node.bounds_at(level).start, level))),
                            false,
                        );
                    }
                }

                same_hunk = false;
                continue;
            }

            if same_hunk && let Some(index) = step.index_in_parent {
                found &= index < node.children().len();
                node = node.child_at_or_last(index);
                same_hunk = false;
                continue;
            }

            if let Some(child) = node.child_with_key(step) {
                node = child;
                same_hunk = step_level == Level::Hunk;
                continue;
            }

            found = false;
            same_hunk = false;
            let neighbor = old
                .and_then(|old| old.ancestor(step_level))
                .and_then(|missing| node.nearest_surviving_sibling(missing));

            match step.key {
                OwnedKey::Commit(_) | OwnedKey::Entry(_) => {
                    let bounds = node.bounds_at(level);
                    let index = match (neighbor, step.index_in_parent) {
                        (Some(Neighbor::Before(sibling)), _) => sibling.bounds_at(level).end,
                        (Some(Neighbor::After(sibling)), _) => sibling.bounds_at(level).start,
                        // Without the old tree, the missing node was before the child that now has its index, or after
                        // the last child.
                        (None, Some(index)) => node
                            .child(index)
                            .map_or(bounds.end, |child| child.bounds_at(level).start),
                        (None, None) => bounds.start,
                    };
                    return (Part::Node(node.nearest(index, level)), false);
                }
                OwnedKey::Hunk(_) => {
                    let hunk = match neighbor {
                        Some(Neighbor::Before(sibling)) => node.child(sibling.index_in_parent() + 1).unwrap_or(sibling),
                        Some(Neighbor::After(sibling)) => sibling
                            .index_in_parent()
                            .checked_sub(1)
                            .and_then(|index| node.child(index))
                            .unwrap_or(sibling),
                        None => node.child_at_or_last(step.index_in_parent.unwrap_or(0)),
                    };

                    // The agent rewrote the hunk, so the line's row may have moved, but its number may still match.
                    let line = steps
                        .peek()
                        .filter(|next| next.key.level() == Level::Line)
                        .and_then(|next| {
                            let matches = |line: &Node<'_, H>| next.key.matches(line.key());

                            hunk.children()
                                .find(matches)
                                .or_else(|| node.descendants(Level::Line).find(matches))
                        });
                    node = match line {
                        Some(line) => {
                            steps.next();

                            line
                        }
                        None => hunk,
                    };
                }
                OwnedKey::Line(_) => {
                    node = match step.index_in_parent {
                        Some(index) => node.child_at_or_last(index),
                        None => step.key.nearest_line(node.children()).expect("the node has lines"),
                    }
                }
                OwnedKey::Token(index) => node = node.child_at_or_last(index),
                OwnedKey::Folder(_) => unreachable!("a folder step returns before"),
            }
        }

        (Part::Node(node), found)
    }
}

/// A position of a selection: the deepest node that the movements reached, or a folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Position {
    Node(Spot),

    /// The folder at this index of the tree's folders.
    Folder(u32),
}

impl Position {
    fn of<H>(part: Part<'_, H>) -> Self {
        match part {
            Part::Node(node) => Self::Node(Spot::of(node)),
            Part::Folder(folder) => Self::Folder(folder.index()),
        }
    }

    fn part<H>(self, tree: &Tree<H>) -> Part<'_, H> {
        match self {
            Self::Node(spot) => Part::Node(spot.node(tree)),
            Self::Folder(index) => Part::Folder(tree.folder_at(index)),
        }
    }

    /// Returns the part that a selection at `level` selects for this position: the folder at the entry level, the
    /// position's ancestor at `level`, and for a position above `level`, its first descendant there, or the position
    /// itself if it has none.
    fn at<H>(self, tree: &Tree<H>, level: Level) -> Part<'_, H> {
        let part = self.part(tree);
        if let Part::Folder(_) = part
            && level == Level::Entry
        {
            return part;
        }

        let node = part.node();
        let at = match node.level() >= level {
            true => node.path().rfind(|ancestor| ancestor.level() <= level),
            false => node.descendants(level).next(),
        };

        Part::Node(at.unwrap_or(node))
    }

    /// Returns the position after `l` from `level` to `child`, the level below: the first node at `child` under this
    /// position, when the position is at `level`, so that the position is never above the level that it selects at,
    /// and otherwise this position, which is already deeper.
    fn entered<H>(self, tree: &Tree<H>, level: Level, child: Level) -> Self {
        match self.part(tree).level() > level {
            true => self,
            false => Self::of(self.at(tree, child)),
        }
    }

    /// Returns the position after `h` from `level` to `parent`, the level above: the node at `parent` that holds this
    /// position, when the position is at `level` and is the node that `l` selects from there, and otherwise this
    /// position, which `l` comes back to. So `l` then `h` leaves the selection as it was, and the positions below the
    /// level are only those that the movements reached.
    fn lifted<H>(self, tree: &Tree<H>, level: Level, parent: Level) -> Self {
        let lifted = Self::of(self.at(tree, parent));

        match self.part(tree).level() == level && Self::of(lifted.at(tree, level)) == self {
            true => lifted,
            false => self,
        }
    }
}

/// A node of a selection's tree, by its level and its index there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Spot {
    level: Level,
    index: u32,
}

impl Spot {
    fn of<H>(node: Node<'_, H>) -> Self {
        Self {
            level: node.level(),
            index: node.index(),
        }
    }

    fn node<H>(self, tree: &Tree<H>) -> Node<'_, H> {
        tree.node_at(self.level, self.index)
    }
}

/// Nodes at one level, from `start` to before `end`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span {
    level: Level,
    start: u32,
    end: u32,

    /// The index of the folder that the range starts with, if it starts with a folder rather than with its first entry,
    /// so that a folder that starts with the range but holds more than the folder is outside it.
    folder: Option<u32>,
}

/// A sibling of a node that a reload removed, found in the new tree.
enum Neighbor<'t, H> {
    /// The sibling came before the removed node.
    Before(Node<'t, H>),

    /// The sibling came after the removed node.
    After(Node<'t, H>),
}

impl<'t, H> Node<'t, H> {
    /// Returns the first hunk of this entry, or the last if `last`, or the entry itself if it has no hunks.
    fn edge_hunk(self, last: bool) -> Self {
        let hunk = match last {
            false => self.children().next(),
            true => self.children().next_back(),
        };

        hunk.filter(|hunk| hunk.level() == Level::Hunk).unwrap_or(self)
    }

    /// Returns the first or, if `last`, the last child, which for a commit is a row of `folds`.
    fn edge_child(self, folds: &Folds, last: bool) -> Option<Part<'t, H>> {
        match (self.level(), last) {
            (Level::Commit, false) => folds.first_row(self),
            (Level::Commit, true) => folds.last_row(self),
            (_, false) => self.children().next().map(Part::Node),
            (_, true) => self.children().next_back().map(Part::Node),
        }
    }

    /// Returns the child with the key of `step`. Among several, such as divergent commits with the same change ID, it
    /// returns the one whose index is nearest to the step's.
    fn child_with_key(self, step: &Step<H>) -> Option<Self>
    where
        H: PartialEq,
    {
        match step.key {
            OwnedKey::Token(index) => self.child(index),
            _ => self.child_matching(step.index_in_parent.unwrap_or(0), |key| step.key.matches(key)),
        }
    }

    /// Returns the child that is nearest to `index` among those whose key `matches` accepts. It looks at the child at
    /// `index` first, and then outwards from it, so a node that kept its index or moved by a few is found without
    /// reading the keys of all the children.
    fn child_matching(self, index: usize, mut matches: impl FnMut(Key<'t, H>) -> bool) -> Option<Self> {
        let index = index.min(self.children().len().checked_sub(1)?);
        let stored = self.child(index).expect("the index is below the number of children");
        if matches(stored.key()) {
            return Some(stored);
        }

        let mut before = self.children().take(index).rev();
        let mut after = self.children().skip(index + 1);
        loop {
            let (previous, next) = (before.next(), after.next());
            if previous.is_none() && next.is_none() {
                return None;
            }

            for candidate in previous.into_iter().chain(next) {
                if matches(candidate.key()) {
                    return Some(candidate);
                }
            }
        }
    }

    /// Returns the child at `index`, or the last child if the node has fewer.
    fn child_at_or_last(self, index: usize) -> Self {
        let mut children = self.children();

        children
            .nth(index.min(children.len() - 1))
            .expect("the node has children")
    }

    /// Finds the sibling nearest to `missing`, a node of the old tree, whose key a child of this node also has, and
    /// returns that child, with whether the sibling came before or after `missing`.
    fn nearest_surviving_sibling(self, missing: Node<'_, H>) -> Option<Neighbor<'t, H>>
    where
        H: Eq + Hash,
    {
        let old_parent = missing.parent()?;
        let old_siblings = old_parent.children().len();
        let index = missing.index_in_parent();
        let keys: HashSet<Key<'_, H>> = self.children().map(Node::key).collect();
        let survivor = |sibling: usize| {
            let sibling = old_parent.child(sibling)?;
            if !keys.contains(&sibling.key()) {
                return None;
            }

            self.child_matching(sibling.index_in_parent(), |key| key == sibling.key())
        };

        (1..old_siblings).find_map(|distance| {
            let before = index.checked_sub(distance).and_then(survivor).map(Neighbor::Before);

            before.or_else(|| survivor(index + distance).map(Neighbor::After))
        })
    }

    /// Returns the node at `level` nearest to `index`, an index at that level: the first one at or after it, or else
    /// the last one before it, within the deepest node of this node's path that has nodes at `level`. Returns this
    /// node if there are none.
    fn nearest(self, index: u32, level: Level) -> Self {
        let tree = self.tree();

        self.path()
            .rev()
            .find_map(|holder| {
                let bounds = holder.bounds_at(level);
                let index = index.clamp(bounds.start, bounds.end);

                tree.nodes_in(level, index..bounds.end)
                    .next()
                    .or_else(|| tree.nodes_in(level, bounds.start..index).next_back())
            })
            .unwrap_or(self)
    }
}
