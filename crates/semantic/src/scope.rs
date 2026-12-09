//! The scopes and the regions of the two syntax trees that the semantic diff compares.
//!
//! The changes are the line changes of the line diff, each trimmed to the bytes that differ between its removed and
//! its added text. Outside the changes, the two texts are the same, so each place in the old text outside the changes
//! corresponds to one place in the new text: the place after the same text, apart from the changes before it. For
//! example, when the line `f(a);` changes into `g(b);`, the change is `f(a` in the old text and `g(b` in the new text.
//! The places before `f` and `g` correspond, and so do the places before `);`, but a place within `f(a` corresponds to
//! no place in the new text.
//!
//! A scope is a pair of nodes, one in each tree, of the same kind and whose starts correspond, as do their ends.
//! Everything around them is the same in both texts, so the semantic diff only compares what lies within them. The
//! walk that finds the scope of a change starts at the smallest node on each side that contains the change, and goes up
//! to the nearest nodes that make a scope.
//!
//! Within a scope, the children of the two nodes split into regions wherever an old and a new child end at the same
//! place, and around each child that lies within lines that the line diff only added or only removed. No token before
//! such a place corresponds to a token after it, so the search compares each region on its own, which keeps it small.

use std::cell::OnceCell;
use std::cmp::Reverse;
use std::ops::Range;

use diff::FileDiff;
use itertools::Itertools;
use syntax::{Language, Node, Tree};

use crate::items::{AtomKind, Entry, entry_reader, is_blank, is_space};
use crate::search::Side;
use crate::{Budget, Unavailable};

/// Finds the pairs of nodes that make the scopes of the changes between the texts of `diff`, which are those of the two
/// trees, in order. A change of spaces between tokens has no scope, because it changes no token.
pub(crate) fn find<'tree>(
    diff: &FileDiff,
    old: &'tree Tree,
    new: &'tree Tree,
    budget: &mut Budget,
) -> Result<Scopes<'tree>, Unavailable> {
    let (old_text, new_text) = (old.text(), new.text());
    let trimmed = Changes::trimmed(diff);
    let old_paths = Paths::new(old.root(), trimmed.0.iter().map(|change| &change.old), budget)?;
    let new_paths = Paths::new(new.root(), trimmed.0.iter().map(|change| &change.new), budget)?;
    let indentation_is_syntax = matches!(old.language(), Language::Yaml | Language::Markdown);
    let (pairs, mut uncovered) = pairs(
        &old_paths,
        old_text,
        &new_paths,
        new_text,
        &trimmed,
        indentation_is_syntax,
        budget,
    )?;

    let line_changes = Changes::of_lines(diff);
    // The root of a tree starts at its first token, after the spaces and the byte order mark at the start of the
    // text. A byte order mark that only one text has is a change that the semantic diff can't compare.
    let (old_root, new_root) = (old.root().byte_range(), new.root().byte_range());
    let mark_len = |text: &str| {
        if text.starts_with('\u{feff}') {
            '\u{feff}'.len_utf8()
        } else {
            0
        }
    };
    let skipped = if mark_len(old_text) == mark_len(new_text) {
        mark_len(old_text)
    } else {
        0
    };
    let covers_root = |text: &str, root: &Range<usize>, range: &Range<usize>| {
        covers(text, root, &(range.start.max(skipped)..range.end.max(skipped)))
    };
    // The tokens outside a root are in no node, so the semantic diff can't compare the lines that they lie on.
    uncovered.extend(
        line_changes
            .0
            .iter()
            .filter(|change| {
                !covers_root(old_text, &old_root, &change.old) || !covers_root(new_text, &new_root, &change.new)
            })
            .cloned(),
    );

    Ok(Scopes {
        line_changes,
        trimmed,
        old_text,
        new_text,
        pairs,
        uncovered,
    })
}

/// The pairs of nodes that make the scopes of the changes of the two trees, from which [`Scopes::read`] reads each
/// scope when the semantic diff compares it.
pub(crate) struct Scopes<'tree> {
    /// The line changes. [`crate::pins`] pins each token outside them to the same token on the other side, so that the
    /// search agrees with the line diff about which lines are the same.
    pub(crate) line_changes: Changes,

    /// The line changes without the bytes at their ends that both texts have.
    trimmed: Changes,

    old_text: &'tree str,
    new_text: &'tree str,
    pairs: Vec<Pair<'tree>>,

    /// The changes with text that isn't blank outside the nodes of their scope or outside the root, which happens when
    /// the root of a tree is an error node that doesn't cover the whole text.
    pub(crate) uncovered: Vec<Change>,
}

impl<'tree> Scopes<'tree> {
    /// The number of scopes.
    pub(crate) fn len(&self) -> usize {
        self.pairs.len()
    }

    /// Reads the entries of the nodes of the scope at `index` around its changes into `scope`, split into regions.
    ///
    /// The entries start at the last ones before the first change that start at the same place in both texts, and
    /// end with the first region that ends after the last change, because the entries before and after are the same
    /// on both sides. Between two changes that lie far apart, the scope skips the entries in the same way.
    pub(crate) fn read(&self, index: usize, scope: &mut Scope<'tree>, budget: &mut Budget) -> Result<(), Unavailable> {
        let pair = &self.pairs[index];
        scope.old_node = Some(pair.old.clone());
        let Scope { old, new, regions, .. } = scope;
        old.clear();
        new.clear();
        regions.clear();
        if is_atom(&pair.old) || is_atom(&pair.new) {
            old.push(Entry::Node(pair.old.clone()));
            new.push(Entry::Node(pair.new.clone()));
            regions.push(Region {
                old: 0..1,
                new: 0..1,
                kind: RegionKind::Changed,
            });
            return Ok(());
        }

        let changes = &self.trimmed;
        // Starts reading the entries at the last entries before `change` on each side that start at the same place,
        // which it appends to `old` and `new`, and returns the readers with the starts of those entries. It reads
        // from earlier places until the first entries of both sides line up. A place at an insertion maps to the
        // place before the inserted text, so that the entries include it.
        let align = |change: &Change, budget: &mut Budget, old: &mut Vec<Entry<'tree>>, new: &mut Vec<Entry<'tree>>| {
            let (old_len, new_len) = (old.len(), new.len());
            let mut start = change.old.start;
            loop {
                budget.tick()?;
                let new_start = changes.new_place(start, Bias::End).unwrap_or(change.new.start);
                let mut old_entries = entry_reader(&pair.old, start, self.old_text);
                let mut new_entries = entry_reader(&pair.new, new_start, self.new_text);
                old.truncate(old_len);
                new.truncate(new_len);
                old_entries.read(old);
                new_entries.read(new);
                let old_first = old.get(old_len).map_or(start, |entry| entry.byte_range().start);
                let new_first = new.get(new_len).map_or(new_start, |entry| entry.byte_range().start);
                let earliest = changes
                    .old_place(new_first, Bias::End)
                    .map_or(old_first, |new_first| new_first.min(old_first));
                if changes.new_place(old_first, Bias::End) == Some(new_first) || earliest >= start {
                    return Ok::<_, Unavailable>(((old_entries, new_entries), (old_first, new_first)));
                }

                start = earliest;
            }
        };
        let mut next_change = pair.changes.start;
        let ((mut old_entries, mut new_entries), _) = align(changes.get(next_change), budget, old, new)?;

        // A node's children that are tokens are those that the parser couldn't fit into the syntax when the node is
        // an error, and the children with children of their own are complete nodes.
        let has_loose_tokens = |node: &Node, entries: &[Entry]| {
            node.is_error()
                && !node.is_injected()
                && entries.iter().any(|entry| match entry {
                    Entry::Node(node) => !node.has_children(),
                    Entry::Token(_) | Entry::Missing(_) => true,
                })
        };
        let region = |old: &[Entry], new: &[Entry], old_range: Range<usize>, new_range: Range<usize>| {
            let (old_region, new_region) = (&old[old_range.clone()], &new[new_range.clone()]);
            let changed = old_region.iter().any(|entry| changes.overlaps_old(&entry.byte_range()))
                || new_region.iter().any(|entry| changes.overlaps_new(&entry.byte_range()));
            let kind = if !changed {
                RegionKind::Unchanged
            } else if has_loose_tokens(&pair.old, old_region) || has_loose_tokens(&pair.new, new_region) {
                RegionKind::SyntaxError
            } else {
                RegionKind::Changed
            };
            Region {
                old: old_range,
                new: new_range,
                kind,
            }
        };

        // The regions end where an old entry and a new entry end at the same place in both texts.
        let (mut old_start, mut new_start) = (0, 0);
        let (mut old_index, mut new_index) = (0, 0);

        loop {
            budget.tick()?;

            if old_index == old.len() {
                old_entries.read(old);
            }

            if new_index == new.len() {
                new_entries.read(new);
            }

            // An entry within lines that the line diff only added or only removed, such as an inserted statement,
            // corresponds to no entry of the other side, so at the start of a region, it makes a region of its own,
            // rather than one that runs on to the end of the next entry of the other side.
            let pending = old_start < old_index || new_start < new_index;
            if !pending
                && new
                    .get(new_index)
                    .is_some_and(|entry| self.line_changes.only_on(Side::New, &entry.byte_range()))
            {
                new_index += 1;
                regions.push(region(old, new, old_start..old_index, new_start..new_index));
                new_start = new_index;
                continue;
            }
            if !pending
                && old
                    .get(old_index)
                    .is_some_and(|entry| self.line_changes.only_on(Side::Old, &entry.byte_range()))
            {
                old_index += 1;
                regions.push(region(old, new, old_start..old_index, new_start..new_index));
                old_start = old_index;
                continue;
            }

            let old_end = old.get(old_index).map(|entry| {
                (
                    entry.byte_range().end,
                    changes.new_place(entry.byte_range().end, Bias::End),
                )
            });
            let new_end = new.get(new_index).map(|entry| entry.byte_range().end);

            match (old_end, new_end) {
                (None, None) => break,
                // Entries of different kinds that end at the same place, such as a loop and the `if` that wraps it now,
                // can hold tokens after that place that correspond, such as a statement after the loop that moved into
                // the `if`.
                (Some((old_end, Some(mapped))), Some(new_end))
                    if mapped == new_end && old[old_index].same_kind(&new[new_index]) =>
                {
                    (old_index, new_index) = (old_index + 1, new_index + 1);
                    regions.push(region(old, new, old_start..old_index, new_start..new_index));
                    (old_start, new_start) = (old_index, new_index);

                    while next_change < pair.changes.end
                        && changes.get(next_change).old.end <= old_end
                        && changes.get(next_change).new.end <= new_end
                    {
                        next_change += 1;
                    }

                    if next_change == pair.changes.end {
                        break;
                    }

                    let change = changes.get(next_change);
                    // The readers seek to the entries before the next change when it lies far away and they have no
                    // entry left that the regions don't hold yet.
                    if change.old.start >= old_end + MIN_SKIP && old_index == old.len() && new_index == new.len() {
                        let (old_len, new_len) = (old.len(), new.len());
                        let (readers, (old_first, new_first)) = align(change, budget, old, new)?;

                        if old_first >= old_end && new_first >= new_end {
                            (old_entries, new_entries) = readers;
                            regions.push(Region {
                                old: old_len..old_len,
                                new: new_len..new_len,
                                kind: RegionKind::Skipped {
                                    start: old_end,
                                    end: old_first,
                                },
                            });
                        } else {
                            // The entries before the next change reach back into those that the scope read.
                            old.truncate(old_len);
                            new.truncate(new_len);
                        }
                    }
                }
                (Some((_, Some(mapped))), Some(new_end)) if mapped > new_end => new_index += 1,
                (None, Some(_)) => new_index += 1,
                // The old entry ends first, or within a change, or the new side has no entries left.
                (Some(_), _) => old_index += 1,
            }
        }

        if old_start < old_index || new_start < new_index {
            regions.push(region(old, new, old_start..old_index, new_start..new_index));
        }

        old.truncate(old_index);
        new.truncate(new_index);

        Ok(())
    }
}

/// The entries of the two nodes of a scope around its changes, split into regions. Its buffers are kept from one
/// scope to the next.
#[derive(Default)]
pub(crate) struct Scope<'tree> {
    /// The entries of the old node, or the node itself when the search compares it as an atom.
    pub(crate) old: Vec<Entry<'tree>>,

    /// The entries of the new node, or the node itself when the search compares it as an atom.
    pub(crate) new: Vec<Entry<'tree>>,

    /// The regions of the entries, in order, which together hold all entries.
    pub(crate) regions: Vec<Region>,

    /// The old node, whose entries the skipped regions leave out.
    pub(crate) old_node: Option<Node<'tree>>,
}

impl Scope<'_> {
    /// The regions that overlap a change, in order.
    pub(crate) fn changed_regions(&self) -> impl Iterator<Item = &Region> {
        self.regions
            .iter()
            .filter(|region| matches!(region.kind, RegionKind::Changed | RegionKind::SyntaxError))
    }
}

/// Entries of a [`Scope`] that start and end at the same place in both texts.
pub(crate) struct Region {
    /// The indices of the region's entries in [`Scope::old`].
    pub(crate) old: Range<usize>,

    /// The indices of the region's entries in [`Scope::new`].
    pub(crate) new: Range<usize>,

    pub(crate) kind: RegionKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RegionKind {
    /// No entry overlaps a change, so the entries have the same text on both sides.
    Unchanged,

    /// An entry overlaps a change.
    Changed,

    /// An entry overlaps a change, and the parser couldn't fit some of the region's tokens into the syntax, which an
    /// error node of the file's own tree holds as its own children. The subtrees of the entries of a changed region can
    /// hold more errors, which their conversion into items finds.
    SyntaxError,

    /// Entries between `start` and `end` in the old text that lie far from the changes, which the scope skipped
    /// without reading them. They have the same text on both sides.
    Skipped { start: usize, end: usize },
}

/// The changes between the two texts, in order.
pub(crate) struct Changes(Vec<Change>);

impl Changes {
    /// The line changes of `diff`, whose lines are the removed and added rows of the diff.
    fn of_lines(diff: &FileDiff) -> Self {
        Self(
            diff.edits()
                .map(|edit| Change {
                    old: edit.old,
                    new: edit.new,
                })
                .collect(),
        )
    }

    /// The line changes of `diff`, each without the bytes at its start and its end that both texts have.
    fn trimmed(diff: &FileDiff) -> Self {
        let changes = diff.edits().filter_map(|edit| {
            let old_text = &diff.old_text()[edit.old.clone()];
            let new_text = &diff.new_text()[edit.new.clone()];
            let (old_bytes, new_bytes) = (old_text.as_bytes(), new_text.as_bytes());
            let mut prefix = old_bytes.iter().zip(new_bytes).take_while(|(a, b)| a == b).count();
            while !(old_text.is_char_boundary(prefix) && new_text.is_char_boundary(prefix)) {
                prefix -= 1;
            }

            let mut suffix = old_bytes[prefix..]
                .iter()
                .rev()
                .zip(new_bytes[prefix..].iter().rev())
                .take_while(|(a, b)| a == b)
                .count();
            while !(old_text.is_char_boundary(old_text.len() - suffix)
                && new_text.is_char_boundary(new_text.len() - suffix))
            {
                suffix -= 1;
            }

            let change = Change {
                old: edit.old.start + prefix..edit.old.end - suffix,
                new: edit.new.start + prefix..edit.new.end - suffix,
            };

            (!change.old.is_empty() || !change.new.is_empty()).then_some(change)
        });

        Self(changes.collect())
    }

    /// The place in the new text that corresponds to `old`, a place in the old text at the start of something if
    /// `bias` is [`Bias::Start`] and at its end otherwise. Returns `None` when `old` lies within a change.
    pub(crate) fn new_place(&self, old: usize, bias: Bias) -> Option<usize> {
        self.place(|change| (&change.old, &change.new), old, bias)
    }

    /// The place in the old text that corresponds to `new`, a place in the new text: the opposite of
    /// [`Changes::new_place`].
    pub(crate) fn old_place(&self, new: usize, bias: Bias) -> Option<usize> {
        self.place(|change| (&change.new, &change.old), new, bias)
    }

    /// The range of the new text whose start and end correspond to those of `old`, a range of the old text, unless one
    /// of them lies within a change.
    pub(crate) fn new_range(&self, old: &Range<usize>) -> Option<Range<usize>> {
        Some(self.new_place(old.start, Bias::Start)?..self.new_place(old.end, Bias::End)?)
    }

    /// The range of the text of the other side than `side` whose start and end correspond to those of `range`,
    /// a range of the text of `side`, unless one of them lies within a change.
    pub(crate) fn other_range(&self, side: Side, range: &Range<usize>) -> Option<Range<usize>> {
        Some(self.other_place(side, range.start)?..self.other_place_of_end(side, range.end)?)
    }

    /// The place in the text of the other side than `side` that corresponds to the start of something at `byte` in the
    /// text of `side`.
    pub(crate) fn other_place(&self, side: Side, byte: usize) -> Option<usize> {
        match side {
            Side::Old => self.new_place(byte, Bias::Start),
            Side::New => self.old_place(byte, Bias::Start),
        }
    }

    fn other_place_of_end(&self, side: Side, byte: usize) -> Option<usize> {
        match side {
            Side::Old => self.new_place(byte, Bias::End),
            Side::New => self.old_place(byte, Bias::End),
        }
    }

    /// The parts of `range` of the text of `side` that lie outside the changes, in order. A change that removes
    /// nothing from `side` splits a part at the place where the other side has text that this side doesn't.
    pub(crate) fn outside(&self, side: Side, range: Range<usize>) -> impl Iterator<Item = Range<usize>> + '_ {
        let side_of = move |change: &Change| match side {
            Side::Old => change.old.clone(),
            Side::New => change.new.clone(),
        };
        let first = self.0.partition_point(|change| side_of(change).end < range.start);
        let mut start = range.start;
        // Each change ends the part before it, and the end of the range ends the last part.
        self.0[first..]
            .iter()
            .map(side_of)
            .take_while(move |change| change.start <= range.end)
            .map(Some)
            .chain([None])
            .filter_map(move |change| {
                let part = start..change.as_ref().map_or(range.end, |change| change.start.min(range.end));

                if let Some(change) = change {
                    start = start.max(change.end);
                }

                (part.start < part.end).then_some(part)
            })
    }

    /// Whether `range` of the old text overlaps a change, or contains an insertion other than at its ends.
    pub(crate) fn overlaps_old(&self, range: &Range<usize>) -> bool {
        self.overlap(|change| &change.old, range)
    }

    /// Whether `range` of the new text overlaps a change, or contains a removal other than at its ends.
    pub(crate) fn overlaps_new(&self, range: &Range<usize>) -> bool {
        self.overlap(|change| &change.new, range)
    }

    /// The parts of `range` of the text of `side` that lie within the changes, in order.
    pub(crate) fn within(&self, side: Side, range: Range<usize>) -> impl Iterator<Item = Range<usize>> + '_ {
        let side = move |change: &Change| match side {
            Side::Old => change.old.clone(),
            Side::New => change.new.clone(),
        };
        let first = self.0.partition_point(|change| side(change).end <= range.start);

        self.0[first..]
            .iter()
            .map(side)
            .take_while(move |change| change.start < range.end)
            .map(move |change| change.start.max(range.start)..change.end.min(range.end))
            .filter(|part| !part.is_empty())
    }

    /// The indices of the changes whose old side overlaps `old` or whose new side overlaps `new`, in order.
    pub(crate) fn touching(&self, old: &Range<usize>, new: &Range<usize>) -> Range<usize> {
        let first = self
            .0
            .partition_point(|change| change.old.end <= old.start && change.new.end <= new.start);
        let end = self
            .0
            .partition_point(|change| change.old.start < old.end || change.new.start < new.end);

        first..end.max(first)
    }

    /// Whether `range`, a range of the text of `side` that isn't empty, lies within lines that only that side has: in a
    /// change whose other side is empty.
    pub(crate) fn only_on(&self, side: Side, range: &Range<usize>) -> bool {
        let sides = |change: &Change| match side {
            Side::Old => (change.old.clone(), change.new.clone()),
            Side::New => (change.new.clone(), change.old.clone()),
        };
        let index = self.0.partition_point(|change| sides(change).0.end < range.end);

        !range.is_empty()
            && self
                .0
                .get(index)
                .map(sides)
                .is_some_and(|(this, other)| other.is_empty() && this.start <= range.start && range.end <= this.end)
    }

    pub(crate) fn get(&self, index: usize) -> &Change {
        &self.0[index]
    }

    /// The place on one side that corresponds to `from`, a place on the other side, where `sides` gives the
    /// range of each change on the side of `from` and on the other side.
    fn place(
        &self,
        sides: impl Fn(&Change) -> (&Range<usize>, &Range<usize>),
        from: usize,
        bias: Bias,
    ) -> Option<usize> {
        // The first change that ends at or after the place.
        let index = self.0.partition_point(|change| sides(change).0.end < from);

        match self.0.get(index).map(&sides) {
            Some((change, _)) if change.start < from && from < change.end => None,
            Some((change, to)) if change.is_empty() && from == change.start => Some(match bias {
                Bias::Start => to.end,
                Bias::End => to.start,
            }),
            Some((change, to)) if from == change.end => Some(to.end),
            Some((change, to)) if from == change.start => Some(to.start),
            // The text between two changes is the same in both texts.
            _ => Some(match index.checked_sub(1).map(|before| sides(&self.0[before])) {
                Some((before, to)) => from - before.end + to.end,
                None => from,
            }),
        }
    }

    /// Whether `range` overlaps the `side` of one of the changes, or contains an empty one other than at its ends.
    fn overlap(&self, side: impl Fn(&Change) -> &Range<usize>, range: &Range<usize>) -> bool {
        let first = self.0.partition_point(|change| side(change).end < range.start);

        self.0[first..]
            .iter()
            .map(side)
            .take_while(|change| change.start <= range.end)
            .any(|change| contains(range, change) || (range.start < change.end && change.start < range.end))
    }
}

/// A change of the old text into the new text: the new text has the bytes `new` where the old text has the bytes `old`.
#[derive(Clone, Debug)]
pub(crate) struct Change {
    pub(crate) old: Range<usize>,
    pub(crate) new: Range<usize>,
}

/// Which place on the other side a place at an insertion corresponds to: the place before the inserted text or the
/// place after it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Bias {
    /// The place is the start of something, which starts after the inserted text, because something that contains the
    /// insertion must start before it.
    Start,

    /// The place is the end of something, which ends before the inserted text.
    End,
}

/// A pair of nodes that make a scope, with the indices of the trimmed changes in it.
struct Pair<'tree> {
    old: Node<'tree>,
    new: Node<'tree>,
    changes: Range<usize>,
}

impl Pair<'_> {
    /// Whether the nodes of this pair lie within those of `outer`.
    fn nests_in(&self, outer: &Self) -> bool {
        let within = |inner: Range<usize>, outer: Range<usize>| outer.start <= inner.start && inner.end <= outer.end;

        within(self.old.byte_range(), outer.old.byte_range()) && within(self.new.byte_range(), outer.new.byte_range())
    }
}

/// The nodes from the root of a tree down to the smallest node that contains each of a list of ranges, which share
/// the nodes that their paths have in common.
struct Paths<'tree> {
    /// The nodes of all paths. The root comes first.
    nodes: Vec<PathNode<'tree>>,

    /// The index in [`Paths::nodes`] of the last node of the path of each range.
    ends: Vec<u32>,
}

impl<'tree> Paths<'tree> {
    /// Finds the paths of `ranges`, which must be sorted and must not overlap, by walking down from `root` once for
    /// all of them. A path ends at a comment or a string, whose children the search doesn't compare.
    fn new<'a>(
        root: Node<'tree>,
        ranges: impl ExactSizeIterator<Item = &'a Range<usize>>,
        budget: &mut Budget,
    ) -> Result<Self, Unavailable> {
        let ranges = ranges.collect_vec();
        let mut paths = Self {
            nodes: vec![PathNode {
                node: root,
                parent: NONE,
                atom: OnceCell::new(),
            }],
            ends: vec![0; ranges.len()],
        };
        // The nodes to walk into, each with the ranges that it contains.
        let mut walk = vec![(0, 0..ranges.len())];
        while let Some((parent, group)) = walk.pop() {
            let node = paths.nodes[parent as usize].node.clone();
            // The ranges that stay with this node, because no child contains them.
            let mut stay = |ranges: Range<usize>| paths.ends[ranges].fill(parent);
            if group.is_empty() || AtomKind::of_node(&node).is_some() {
                stay(group);
                continue;
            }

            let mut next = group.start;
            let mut children = Vec::new();
            let mut node_children = node.children_from(ranges[next].start);
            let mut last_end = 0;
            loop {
                budget.tick()?;
                // A seek skips the children between two ranges that lie far apart.
                if last_end > 0 && ranges[next].start > last_end + MIN_SKIP {
                    node_children = node.children_from(ranges[next].start);
                }

                let Some(child) = node_children.next() else {
                    break;
                };
                last_end = child.byte_range().end;
                let child_range = child.byte_range();
                if child_range.is_empty() {
                    continue;
                }

                // The ranges that start before the child, or at its start when they are empty, stay.
                let first = next;
                while next < group.end
                    && (ranges[next].start < child_range.start
                        || (ranges[next].is_empty() && ranges[next].start == child_range.start))
                {
                    next += 1;
                }
                stay(first..next);

                let first = next;
                // The ranges are sorted and don't overlap, so those that the child contains come first.
                next += ranges[next..group.end].partition_point(|range| contains(&child_range, range));

                if first < next {
                    children.push((child, first..next));
                }

                if next == group.end {
                    break;
                }
            }

            stay(next..group.end);

            for (child, contained) in children {
                let index = paths.nodes.len() as u32;
                paths.nodes.push(PathNode {
                    node: child,
                    parent,
                    atom: OnceCell::new(),
                });
                walk.push((index, contained));
            }
        }

        Ok(paths)
    }
}

struct PathNode<'tree> {
    node: Node<'tree>,

    /// The index of the node's parent in [`Paths::nodes`], or [`NONE`] for the root.
    parent: u32,

    /// Whether the node [is an atom](is_atom), computed the first time that a change of spaces needs it. Many changes
    /// of spaces can lie in the same node, such as blank lines between the items of a file, and the answer can take a
    /// scan of the injections in the node.
    atom: OnceCell<bool>,
}

impl PathNode<'_> {
    fn is_atom(&self) -> bool {
        *self.atom.get_or_init(|| is_atom(&self.node))
    }
}

/// Returns the pairs of nodes that make the scopes of `changes`, the trimmed changes, in order, given the paths to the
/// changes, and the changes that have text that isn't blank outside the nodes of their pair. A pair holds the changes
/// of the pairs that nest in it.
fn pairs<'tree>(
    old_paths: &Paths<'tree>,
    old_text: &str,
    new_paths: &Paths<'tree>,
    new_text: &str,
    changes: &Changes,
    indentation_is_syntax: bool,
    budget: &mut Budget,
) -> Result<(Vec<Pair<'tree>>, Vec<Change>), Unavailable> {
    let mut pairs: Vec<Pair> = Vec::new();
    let mut uncovered = Vec::new();
    for (index, change) in changes.0.iter().enumerate() {
        budget.tick()?;
        let (old_end, new_end) = (old_paths.ends[index], new_paths.ends[index]);
        let blank = |text: &str, range: &Range<usize>| is_blank(&text[range.clone()]);
        let (old_smallest, new_smallest) = (&old_paths.nodes[old_end as usize], &new_paths.nodes[new_end as usize]);
        if blank(old_text, &change.old)
            && blank(new_text, &change.new)
            && !old_smallest.is_atom()
            && !new_smallest.is_atom()
            && !joins_words(&old_smallest.node, old_text, &change.old)
            && !joins_words(&new_smallest.node, new_text, &change.new)
            && !holds_error(&old_smallest.node, &change.old)
            && !holds_error(&new_smallest.node, &change.new)
            && !(indentation_is_syntax && (indents(old_text, &change.old) || indents(new_text, &change.new)))
        {
            // A change of spaces between tokens changes no token, unless it is in an atom, joins or splits words of
            // text between children, lies in an error node, or changes the indentation that nests YAML or Markdown.
            continue;
        }

        let (old_node, new_node) = scope_nodes(old_paths, old_end, new_paths, new_end, changes);
        let pair = Pair {
            old: old_paths.nodes[old_node as usize].node.clone(),
            new: new_paths.nodes[new_node as usize].node.clone(),
            changes: index..index + 1,
        };
        if !covers(old_text, &pair.old.byte_range(), &change.old)
            || !covers(new_text, &pair.new.byte_range(), &change.new)
        {
            uncovered.push(change.clone());
            continue;
        }
        if let Some(last) = pairs.last_mut()
            && pair.nests_in(last)
        {
            last.changes.end = pair.changes.end;
            continue;
        }

        let mut pair = pair;
        while let Some(last) = pairs.last()
            && last.nests_in(&pair)
        {
            pair.changes.start = last.changes.start;
            pairs.pop();
        }

        pairs.push(pair);
    }

    Ok((pairs, uncovered))
}

/// The indices in the paths of the deepest pair of nodes that make a scope on the paths from the roots to `old_end` and
/// `new_end`, or of the roots.
fn scope_nodes(old_paths: &Paths, old_end: u32, new_paths: &Paths, new_end: u32, changes: &Changes) -> (u32, u32) {
    // Along a path up, the nodes start at the same byte or earlier and end at the same byte or later, so going up
    // the old path, the new node with the corresponding range can only lie further up the new path.
    let key = |range: &Range<usize>| (range.start, Reverse(range.end));
    let mut new_index = new_end;
    let mut old_index = old_end;
    while old_index != NONE {
        let old_node = &old_paths.nodes[old_index as usize];

        if let Some(range) = changes.new_range(&old_node.node.byte_range()) {
            while new_paths.nodes[new_index as usize].parent != NONE
                && key(&new_paths.nodes[new_index as usize].node.byte_range()) > key(&range)
            {
                new_index = new_paths.nodes[new_index as usize].parent;
            }

            let mut candidate = new_index;
            while candidate != NONE && new_paths.nodes[candidate as usize].node.byte_range() == range {
                if new_paths.nodes[candidate as usize].node.kind() == old_node.node.kind() {
                    return (old_index, candidate);
                }

                candidate = new_paths.nodes[candidate as usize].parent;
            }
        }

        old_index = old_node.parent;
    }

    (0, 0)
}

/// Whether the node with `node_bytes` covers the text of `range` that isn't blank.
fn covers(text: &str, node_bytes: &Range<usize>, range: &Range<usize>) -> bool {
    // The parts of the range before and after the node. A part is empty, with its start after its end, when the range
    // doesn't reach past the node on that side, and `str::get` gives `None` for it.
    let blank = |part: Range<usize>| is_blank(text.get(part).unwrap_or_default());

    blank(range.start..range.end.min(node_bytes.start)) && blank(range.start.max(node_bytes.end)..range.end)
}

/// Whether the spaces of `range`, which lies in `node` and in none of its children, join two words or split one, such
/// as the space of `hello world`. That changes the tokens when a word is text between the children of `node`, which
/// no child covers. Spaces between two children change no token, because the parser decides where its tokens end.
fn joins_words(node: &Node, text: &str, range: &Range<usize>) -> bool {
    let Some(before) = text[..range.start].chars().next_back() else {
        return false;
    };
    let Some(after) = text[range.end..].chars().next() else {
        return false;
    };

    let between_children = |byte: usize| {
        node.children_from(byte)
            .next()
            .is_none_or(|child| !child.byte_range().contains(&byte))
    };

    !is_space(before)
        && !is_space(after)
        && (between_children(range.start - before.len_utf8()) || between_children(range.end))
}

/// Whether `range`, which lies in `node` and in none of its children with text, lies in an error node of the file's own
/// tree: `node` itself or a child that holds only spaces, such as the line break that TOML doesn't allow in an inline
/// table.
fn holds_error(node: &Node, range: &Range<usize>) -> bool {
    let is_error = |node: &Node| node.is_error() && !node.is_injected();

    is_error(node)
        || node
            .children_from(range.start)
            .take_while(|child| child.byte_range().start <= range.end)
            .any(|child| is_error(&child))
}

/// Whether the spaces of `range` are part of the indentation of a line: they lie within one line, after only spaces.
fn indents(text: &str, range: &Range<usize>) -> bool {
    let line_start = text[..range.start].rfind('\n').map_or(0, |newline| newline + 1);

    !text[range.clone()].contains('\n') && is_blank(&text[line_start..range.start])
}

/// Whether the search compares `node` as an atom, rather than looking into it: a comment, a string or a leaf.
fn is_atom(node: &Node) -> bool {
    AtomKind::of_node(node).is_some() || !node.has_children()
}

/// Whether `outer` contains `inner`, which, when `inner` is empty, must lie strictly within `outer`: an insertion at
/// the start of a node comes before the node, and an insertion at its end comes after it.
fn contains(outer: &Range<usize>, inner: &Range<usize>) -> bool {
    if inner.is_empty() {
        outer.start < inner.start && inner.start < outer.end
    } else {
        outer.start <= inner.start && inner.end <= outer.end
    }
}

/// The index of no node.
const NONE: u32 = u32::MAX;

/// The fewest bytes between the end of what a walk read and the next change for which the walk seeks to the change
/// rather than reading on: a seek takes a few microseconds, about as long as reading a few hundred bytes of entries.
const MIN_SKIP: usize = 256;
