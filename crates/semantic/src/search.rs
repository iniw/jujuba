//! The search for the tokens that changed between the two sides of a region, as difftastic finds them: the cheapest
//! path through a graph whose vertices are positions in both sides, and whose edges keep the items at those positions
//! unchanged or mark them as novel.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::collections::hash_map::Entry as MapEntry;
use std::hash::Hash;
use std::ops::Range;

use rustc_hash::FxHashMap;

use crate::items::{AtomKind, Item, ItemKind, Items};
use crate::pins::Pins;
use crate::scope::Changes;
use crate::words::Words;
use crate::{Budget, Changed, Failure, FallbackReason};

/// The search, with its buffers, which it keeps from one region to the next.
pub(crate) struct Search {
    /// The most vertices that the search of one region may find.
    max_vertices: u32,

    /// The vertices that the search found, in the order it found them.
    vertices: Vec<Vertex>,

    /// The index in [`Search::vertices`] of the vertex at each pair of positions and top of the stack.
    vertex_indices: FxHashMap<(u32, u32, Top), u32>,

    /// The vertices to visit, by their distance from the start and then by their index.
    queue: BinaryHeap<Reverse<(u32, u32)>>,

    /// The frames of the stacks of all vertices. A stack is the index of its top frame, or [`NONE`] when it is
    /// empty, and frames are never changed, so stacks share the frames below their tops.
    frames: Vec<Frame>,

    /// Whether vertices are told apart by their whole stack rather than by its top.
    exact: bool,

    /// The index of each frame by the stack below it and what it entered, while vertices are told apart by their
    /// whole stack.
    interned: FxHashMap<(u32, Entered), u32>,

    /// The items of one level of the old side, which the search skips at the start and the end when they are the same
    /// on both sides.
    old_level: Vec<u32>,

    /// The items of one level of the new side, as [`Search::old_level`].
    new_level: Vec<u32>,

    pins: Pins,

    /// The words of the comments and strings that the search compares.
    words: Words,

    /// The items that the search kept unchanged, as the index of the first old item, the index of the first new item
    /// and the number of items from there, which [`Search::move_off_context_rows`] reads.
    kept: Vec<Kept>,
}

impl Search {
    /// A search that finds at most `max_vertices` vertices in the graph of one region.
    pub(crate) fn new(max_vertices: u32) -> Self {
        Self {
            max_vertices,
            vertices: Vec::new(),
            vertex_indices: FxHashMap::default(),
            queue: BinaryHeap::new(),
            frames: Vec::new(),
            exact: false,
            interned: FxHashMap::default(),
            old_level: Vec::new(),
            new_level: Vec::new(),
            pins: Pins::default(),
            words: Words::default(),
            kept: Vec::new(),
        }
    }

    /// Finds the tokens that changed between the items of `old` and `new`, whose texts differ by the line changes
    /// `line_changes`, and appends them to `changed`.
    ///
    /// It first skips the items that both sides have at their start and end, and enters lists that are the only
    /// items left on both sides and have the same delimiters, as long as that leaves something to compare. It then
    /// searches the cheapest path through what is left. The search fails with [`FallbackReason::TooComplex`] when it
    /// finds more vertices than its limit, and with [`FallbackReason::ContextParsedDifferently`] when the pins allow no
    /// path or a delimiter that it marks lies on a context row and can't move off it.
    pub(crate) fn diff(
        &mut self,
        old: &Items,
        new: &Items,
        line_changes: &Changes,
        budget: &mut Budget,
        changed: &mut Changed,
    ) -> Result<(), Failure> {
        if old.tokens == new.tokens {
            return Ok(());
        }

        self.pins.find(old, new, line_changes, budget)?;
        self.kept.clear();
        let (old_count, new_count) = (changed.old.len(), changed.new.len());
        self.compare(old, new, line_changes, budget, changed)?;
        self.move_off_context_rows(old, new, line_changes, changed, old_count, new_count)?;

        Ok(())
    }

    /// Finds the tokens that changed between the items of `old` and `new`, as [`Search::diff`] describes.
    fn compare(
        &mut self,
        old: &Items,
        new: &Items,
        line_changes: &Changes,
        budget: &mut Budget,
        changed: &mut Changed,
    ) -> Result<(), Failure> {
        let (mut old_items, mut new_items) = (0..old.items.len() as u32, 0..new.items.len() as u32);

        loop {
            level(old, old_items, &mut self.old_level);
            level(new, new_items, &mut self.new_level);
            let pins = &self.pins;
            let same = |&(&a, &b): &(&u32, &u32)| {
                old.items[a as usize].same_content(&new.items[b as usize]) && pins.may_keep(a, b)
            };
            let prefix = self.old_level.iter().zip(&self.new_level).take_while(same).count();
            let suffix = self.old_level[prefix..]
                .iter()
                .rev()
                .zip(self.new_level[prefix..].iter().rev())
                .take_while(same)
                .count();
            let old_rest = &self.old_level[prefix..self.old_level.len() - suffix];
            let new_rest = &self.new_level[prefix..self.new_level.len() - suffix];
            let end_of = |items: &Items, rest: &[u32]| rest.last().map_or(0, |&last| items.items[last as usize].next);
            let skipped = (self.old_level[..prefix].iter().zip(&self.new_level[..prefix])).chain(
                self.old_level[self.old_level.len() - suffix..]
                    .iter()
                    .zip(&self.new_level[self.new_level.len() - suffix..]),
            );
            self.kept.extend(skipped.map(|(&old_index, &new_index)| Kept {
                old: old_index,
                new: new_index,
                len: old.items[old_index as usize].next - old_index,
            }));

            match (old_rest, new_rest) {
                (&[a], &[b]) if old.same_delimiters(a, new, b) && self.pins.may_pair(a, b) => {
                    self.keep_delimiters(old, a, new, b);
                    old_items = a + 1..old.items[a as usize].next - 1;
                    new_items = b + 1..new.items[b as usize].next - 1;
                }
                ([], []) => return Ok(()),
                ([], &[first, ..]) => {
                    mark_all(
                        new,
                        first..end_of(new, new_rest),
                        line_changes,
                        Side::New,
                        &mut changed.new,
                    );
                    return Ok(());
                }
                (&[first, ..], []) => {
                    mark_all(
                        old,
                        first..end_of(old, old_rest),
                        line_changes,
                        Side::Old,
                        &mut changed.old,
                    );
                    return Ok(());
                }
                (&[old_first, ..], &[new_first, ..]) => {
                    let old_range = old_first..end_of(old, old_rest);
                    let new_range = new_first..end_of(new, new_rest);
                    return self.cheapest_path(old, new, (old_range, new_range), line_changes, budget, changed);
                }
            }
        }
    }

    /// Records that the search keeps the delimiters of the old list at `a` and the new list at `b` unchanged.
    fn keep_delimiters(&mut self, old: &Items, a: u32, new: &Items, b: u32) {
        self.kept.push(Kept { old: a, new: b, len: 1 });
        self.kept.push(Kept {
            old: old.items[a as usize].next - 1,
            new: new.items[b as usize].next - 1,
            len: 1,
        });
    }

    /// Moves each mark of a token on a context row, in `changed` after the marks that it had at `counts`, to the
    /// token that the search kept unchanged with the token at the same place on the other side, which must have the
    /// same text and lie on a changed row. For example, when code that ends with a `}` line is wrapped in a block, the
    /// line diff shows the old `}` and the `}` of the new block as the same context row, and the `}` of the wrapped
    /// code as added, while the search keeps the old `}` unchanged with the `}` of the wrapped code and marks the `}`
    /// of the new block. The mark moves to the `}` of the wrapped code, and the old `}` counts as kept with the `}` of
    /// the new block instead. When the token that the search kept lies on a context row too, as when a block is
    /// wrapped around nested blocks, the mark moves on in the same way. The tokens between the marked token and the
    /// token that the mark moves to are marked on both sides, or the tokens that stay unchanged wouldn't be in the
    /// same order on both sides. A mark whose token has a novel token of the same text at the same place on the other
    /// side is dropped, because the two are the same token, which the trees parse differently, such as the `}` of
    /// Nix's `rec { … }`, which is a list's delimiter in `{ … }`.
    ///
    /// Fails with [`FallbackReason::ContextParsedDifferently`] when a mark has no such token, or when a token between
    /// lies on a context row.
    fn move_off_context_rows(
        &mut self,
        old: &Items,
        new: &Items,
        line_changes: &Changes,
        changed: &mut Changed,
        old_count: usize,
        new_count: usize,
    ) -> Result<(), FallbackReason> {
        let on_context_row =
            |side: Side, bytes: &Range<usize>| line_changes.within(side, bytes.clone()).next().is_none();
        if !changed.old[old_count..]
            .iter()
            .any(|mark| on_context_row(Side::Old, mark))
            && !changed.new[new_count..]
                .iter()
                .any(|mark| on_context_row(Side::New, mark))
        {
            return Ok(());
        }

        self.kept.sort_unstable_by_key(|run| run.old);
        // The marks that the moves add on each side.
        let (mut old_added, mut new_added) = (Vec::new(), Vec::new());

        for side in [Side::Old, Side::New] {
            let (this, other, marks, count) = match side {
                Side::Old => (old, new, &mut changed.old, old_count),
                Side::New => (new, old, &mut changed.new, new_count),
            };
            let marks = &mut marks[count..];
            marks.sort_unstable_by_key(|mark| mark.start);
            let marked = |bytes: &Range<usize>| {
                let index = marks.partition_point(|mark| mark.end <= bytes.start);

                marks.get(index).is_some_and(|mark| mark.start < bytes.end)
            };
            // The token of this side that the search kept unchanged with a token of the other side, and the reverse.
            let kept = |side: Side, index: u32| match side {
                Side::Old => kept_with(&self.kept, |run| (run.new, run.old, run.len), index),
                Side::New => kept_with(&self.kept, |run| (run.old, run.new, run.len), index),
            };
            let other_side = side.other();

            let mut moves = Vec::new();
            for (index, mark) in marks.iter().enumerate().filter(|(_, mark)| on_context_row(side, mark)) {
                let mut token = this
                    .token_at(mark.start)
                    .ok_or(FallbackReason::ContextParsedDifferently)?;
                let mut chain = vec![token];
                // Each step goes to the token at the same place on the other side, and from there to the token of
                // this side that the search kept with it.
                let target = loop {
                    let across = line_changes
                        .other_place(side, this.items[token as usize].bytes.start as usize)
                        .and_then(|place| other.token_at(place))
                        .filter(|&across| other.text_of(&other.items[across as usize]) == this.text_at(mark))
                        .ok_or(FallbackReason::ContextParsedDifferently)?;
                    let Some(next) = kept(side, across) else {
                        break None;
                    };
                    let next_bytes = this.items[next as usize]
                        .token_bytes()
                        .ok_or(FallbackReason::ContextParsedDifferently)?;
                    if this.text_at(&next_bytes) != this.text_at(mark) || chain.contains(&next) {
                        return Err(FallbackReason::ContextParsedDifferently);
                    }

                    chain.push(next);
                    token = next;
                    if !on_context_row(side, &next_bytes) {
                        break Some(next);
                    }
                };
                let Some(target) = target else {
                    // The token at the same place on the other side is novel too, so the two count as kept unchanged
                    // with each other, unless a pair of kept tokens crosses them.
                    let across = line_changes
                        .other_place(side, mark.start)
                        .and_then(|place| other.token_at(place))
                        .ok_or(FallbackReason::ContextParsedDifferently)?;
                    let (old_index, new_index) = match side {
                        Side::Old => (chain[0], across),
                        Side::New => (across, chain[0]),
                    };
                    if chain.len() > 1 || crosses(&self.kept, old_index, new_index) {
                        return Err(FallbackReason::ContextParsedDifferently);
                    }

                    moves.push((index, mark.start..mark.start));
                    continue;
                };

                let first = chain[0].min(target);
                let last = chain[0].max(target);

                for between in first + 1..last {
                    let Some(bytes) = this.items[between as usize].token_bytes() else {
                        continue;
                    };
                    if marked(&bytes) || chain.contains(&between) {
                        continue;
                    }

                    let partner = kept(other_side, between).ok_or(FallbackReason::ContextParsedDifferently)?;
                    let partner_bytes = other.items[partner as usize]
                        .token_bytes()
                        .ok_or(FallbackReason::ContextParsedDifferently)?;
                    if on_context_row(side, &bytes) || on_context_row(other_side, &partner_bytes) {
                        return Err(FallbackReason::ContextParsedDifferently);
                    }

                    let (this_added, other_added) = match side {
                        Side::Old => (&mut old_added, &mut new_added),
                        Side::New => (&mut new_added, &mut old_added),
                    };
                    this_added.push(bytes);
                    other_added.push(partner_bytes);
                }

                let target_bytes = this.items[target as usize]
                    .token_bytes()
                    .ok_or(FallbackReason::ContextParsedDifferently)?;
                moves.push((index, target_bytes));
            }

            for (index, moved) in moves {
                marks[index] = moved;
            }
        }

        changed.old.extend(old_added);
        changed.new.extend(new_added);

        Ok(())
    }

    /// Searches the cheapest path through the item ranges `old_range` of `old` and `new_range` of `new` with Dijkstra's
    /// algorithm, and appends the byte ranges of the tokens that its edges highlight to `changed`.
    fn cheapest_path(
        &mut self,
        old: &Items,
        new: &Items,
        (old_range, new_range): (Range<u32>, Range<u32>),
        line_changes: &Changes,
        budget: &mut Budget,
        changed: &mut Changed,
    ) -> Result<(), Failure> {
        self.words.clear();
        let end = (old_range.end, new_range.end);
        // A vertex keeps the stack of the cheapest path to it, but the pins can make the end unreachable from that
        // stack, when a pinned item lies in a list that the stack entered together with a list of the other side
        // that doesn't hold its partner. Then the queue empties although a path exists, and the search runs again
        // with vertices told apart by their whole stack.
        let mut found = None;
        for exact in [false, true] {
            self.exact = exact;
            self.vertices.clear();
            reset(&mut self.vertex_indices);
            reset(&mut self.interned);
            self.queue.clear();
            self.frames.clear();
            self.add(Vertex {
                old: old_range.start,
                new: new_range.start,
                stack: NONE,
                distance: 0,
                predecessor: NONE,
                edge: Edge::Start,
            });

            while let Some(Reverse((distance, index))) = self.queue.pop() {
                let vertex = self.vertices[index as usize];
                if distance > vertex.distance {
                    continue;
                }
                if (vertex.old, vertex.new, vertex.stack) == (end.0, end.1, NONE) {
                    found = Some(index);
                    break;
                }

                budget.spend(1)?;

                self.visit(index, old, new, end, budget)?;
                if self.vertices.len() > self.max_vertices as usize {
                    return Err(FallbackReason::TooComplex.into());
                }
            }

            if found.is_some() {
                break;
            }
        }

        // Without a path even then, the pins contradict each other, which happens when the trees parse the same text
        // differently.
        let end_vertex = found.ok_or(FallbackReason::ContextParsedDifferently)?;

        let mut index = end_vertex;
        while let Vertex { predecessor, edge, .. } = self.vertices[index as usize]
            && predecessor != NONE
        {
            let from = self.vertices[predecessor as usize];

            match edge {
                Edge::NovelOld => mark(old, from.old, line_changes, Side::Old, &mut changed.old),
                Edge::NovelNew => mark(new, from.new, line_changes, Side::New, &mut changed.new),
                Edge::Replaced => {
                    self.words
                        .push_changed((old, from.old), (new, from.new), line_changes, budget, changed)?;
                }
                Edge::Unchanged => {
                    let len = old.items[from.old as usize].next - from.old;
                    self.kept.push(Kept {
                        old: from.old,
                        new: from.new,
                        len,
                    });
                }
                Edge::EnterUnchanged => self.keep_delimiters(old, from.old, new, from.new),
                Edge::Start => {}
            }

            index = predecessor;
        }

        Ok(())
    }

    /// Adds the edges that leave the vertex at `index`. A pinned item only has the edges that keep it unchanged with
    /// its partner or compare its words with those of its partner, and an unpairable item only has the edge that marks
    /// it as novel.
    fn visit(
        &mut self,
        index: u32,
        old: &Items,
        new: &Items,
        end: (u32, u32),
        budget: &mut Budget,
    ) -> Result<(), Failure> {
        let vertex = self.vertices[index as usize];
        let old_item = item_at(old, vertex.old, end.0);
        let new_item = item_at(new, vertex.new, end.1);
        let take = |search: &mut Self, old_place, new_place, stack, edge, cost: u32| {
            let to = Vertex {
                old: old_place,
                new: new_place,
                stack,
                distance: vertex.distance.saturating_add(cost),
                predecessor: index,
                edge,
            };
            search.step(old, new, to);
        };

        if let (Some(a), Some(b)) = (old_item, new_item) {
            let depth_cost = a.depth.abs_diff(b.depth).min(Edge::MAX_DEPTH_COST);
            let keepable = a.same_content(b) && self.pins.may_keep(vertex.old, vertex.new);

            if keepable {
                let punctuation = matches!(old.text_of(a), "," | ";" | ".");
                let cost = Edge::UNCHANGED + depth_cost + if punctuation { Edge::PUNCTUATION } else { 0 };
                take(self, a.next, b.next, vertex.stack, Edge::Unchanged, cost);
            }

            // Entering two lists with the same items leads to the same positions as keeping them unchanged as wholes,
            // at a higher cost, unless the pins of their items forbid keeping them as wholes.
            let pairable = self.pins.may_pair(vertex.old, vertex.new);

            if pairable && !keepable && old.same_delimiters(vertex.old, new, vertex.new) {
                let stack = self.push(vertex.stack, Entered::Both);
                let cost = Edge::ENTER_UNCHANGED + depth_cost;
                take(self, vertex.old + 1, vertex.new + 1, stack, Edge::EnterUnchanged, cost);
            }

            // A comment or a string that is pinned to its partner may only be compared with it, so their words are
            // compared even when they don't resemble each other.
            if let (ItemKind::Atom(kind @ (AtomKind::Comment | AtomKind::String)), ItemKind::Atom(other_kind)) =
                (a.kind, b.kind)
                && pairable
                && kind == other_kind
                && a.hash != b.hash
                && let Some(similarity) = self
                    .words
                    .similarity(old, vertex.old, new, vertex.new, budget)?
                    .or((self.pins.old_partner(vertex.old) == Some(vertex.new)).then_some(0))
            {
                let cost = Edge::REPLACED + 100 - similarity;
                take(self, a.next, b.next, vertex.stack, Edge::Replaced, cost);
            }
        }

        if let Some(a) = old_item
            && self.pins.old_partner(vertex.old).is_none()
        {
            let (next, stack) = match a.kind {
                ItemKind::List => (vertex.old + 1, self.push_novel(vertex.stack, Side::Old)),
                ItemKind::Atom(_) | ItemKind::End => (a.next, vertex.stack),
            };
            take(self, next, vertex.new, stack, Edge::NovelOld, Edge::NOVEL);
        }

        if let Some(b) = new_item
            && self.pins.new_partner(vertex.new).is_none()
        {
            let (next, stack) = match b.kind {
                ItemKind::List => (vertex.new + 1, self.push_novel(vertex.stack, Side::New)),
                ItemKind::Atom(_) | ItemKind::End => (b.next, vertex.stack),
            };
            take(self, vertex.old, next, stack, Edge::NovelNew, Edge::NOVEL);
        }

        Ok(())
    }

    /// Takes the edge to `to`, a vertex that the search may not have yet, after leaving the lists whose ends its
    /// positions reached, and records the edge if it is the cheapest path to that vertex so far.
    fn step(&mut self, old: &Items, new: &Items, mut to: Vertex) {
        let at_end = |items: &Items, position: u32| {
            items
                .items
                .get(position as usize)
                .is_some_and(|item| item.kind == ItemKind::End)
        };

        while let Some(&Frame { entered, below }) = self.frames.get(to.stack as usize) {
            match entered {
                Entered::Both if at_end(old, to.old) && at_end(new, to.new) => {
                    (to.old, to.new, to.stack) = (to.old + 1, to.new + 1, below);
                }
                Entered::Either {
                    old: old_lists,
                    new: new_lists,
                } if old_lists > 0 && at_end(old, to.old) => {
                    to.old += 1;
                    to.stack = self.either(below, old_lists - 1, new_lists);
                }
                Entered::Either {
                    old: old_lists,
                    new: new_lists,
                } if new_lists > 0 && at_end(new, to.new) => {
                    to.new += 1;
                    to.stack = self.either(below, old_lists, new_lists - 1);
                }
                Entered::Both | Entered::Either { .. } => break,
            }
        }

        let top = self.top(to.stack);

        match self.vertex_indices.entry((to.old, to.new, top)) {
            MapEntry::Occupied(entry) => {
                let index = *entry.get();
                let vertex = &mut self.vertices[index as usize];
                // A vertex that the search visited has its final distance, which no later path undercuts.
                if to.distance < vertex.distance {
                    *vertex = to;
                    self.queue.push(Reverse((to.distance, index)));
                }
            }
            MapEntry::Vacant(_) => self.add(to),
        }
    }

    fn add(&mut self, vertex: Vertex) {
        let index = self.vertices.len() as u32;
        let top = self.top(vertex.stack);
        self.vertex_indices.insert((vertex.old, vertex.new, top), index);
        self.vertices.push(vertex);
        self.queue.push(Reverse((vertex.distance, index)));
    }

    fn top(&self, stack: u32) -> Top {
        if self.exact {
            return Top::Stack(stack);
        }

        match self.frames.get(stack as usize).map(|frame| frame.entered) {
            None => Top::Empty,
            Some(Entered::Both) => Top::Both,
            Some(Entered::Either { old, new }) => Top::Either {
                old: old > 0,
                new: new > 0,
            },
        }
    }

    fn push(&mut self, below: u32, entered: Entered) -> u32 {
        let index = self.frames.len() as u32;

        if self.exact {
            // Equal stacks share their frames, so that a stack's index tells it apart from other stacks.
            let interned = *self.interned.entry((below, entered)).or_insert(index);
            if interned != index {
                return interned;
            }
        }

        self.frames.push(Frame { entered, below });

        index
    }

    /// Enters a novel list on `side`.
    fn push_novel(&mut self, stack: u32, side: Side) -> u32 {
        let (below, (old_lists, new_lists)) = match self.frames.get(stack as usize) {
            Some(&Frame {
                entered: Entered::Either { old, new },
                below,
            }) => (below, (old, new)),
            Some(Frame {
                entered: Entered::Both, ..
            })
            | None => (stack, (0, 0)),
        };
        let (old_lists, new_lists) = match side {
            Side::Old => (old_lists + 1, new_lists),
            Side::New => (old_lists, new_lists + 1),
        };

        self.push(
            below,
            Entered::Either {
                old: old_lists,
                new: new_lists,
            },
        )
    }

    /// The stack with an [`Entered::Either`] of `old` and `new` lists on `below`, which is `below` itself when both
    /// are 0.
    fn either(&mut self, below: u32, old: u32, new: u32) -> u32 {
        if old == 0 && new == 0 {
            below
        } else {
            self.push(below, Entered::Either { old, new })
        }
    }
}

/// A side of a region.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Side {
    Old,
    New,
}

impl Side {
    pub(crate) fn other(self) -> Self {
        match self {
            Self::Old => Self::New,
            Self::New => Self::Old,
        }
    }
}

/// Empties `map`, and shrinks it to `MAP_CAPACITY` when it is much larger than its last use needed, because clearing
/// a map writes all of its capacity, which a single large region would make every later region pay.
pub(crate) fn reset<K: Eq + Hash, V>(map: &mut FxHashMap<K, V>) {
    /// The capacity that a map keeps, so that the regions of medium size don't grow it again from nothing.
    const MAP_CAPACITY: usize = 1 << 12;

    if map.capacity() > 64 * map.len().max(MAP_CAPACITY / 64) {
        *map = FxHashMap::with_capacity_and_hasher(MAP_CAPACITY, Default::default());
    } else {
        map.clear();
    }
}

/// A pair of positions in the two sides, with the lists that the search entered to reach them.
#[derive(Clone, Copy)]
struct Vertex {
    /// The index of the next item of the old side.
    old: u32,

    /// The index of the next item of the new side.
    new: u32,

    stack: u32,

    /// The cost of the cheapest path from the start that the search found so far.
    distance: u32,

    /// The vertex before this one on that path, or [`NONE`] for the start.
    predecessor: u32,

    /// The edge from the predecessor to this vertex.
    edge: Edge,
}

/// What an edge does with the items at the positions of the vertex that it leaves.
///
/// The costs are those of difftastic 0.72. They only matter relative to each other: an unchanged item costs far less
/// than a novel one, so the search keeps as many items unchanged as it can, and among the paths that keep the same
/// items unchanged, it prefers those that keep items at the same depth and that keep words rather than punctuation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edge {
    /// The edge to the start, which has no predecessor.
    Start,

    /// The items are the same, so the edge skips both.
    Unchanged,

    /// The items are lists with the same delimiters, so the edge enters both and keeps their delimiters unchanged.
    EnterUnchanged,

    /// The items are comments or strings that resemble each other or are pinned to each other, so the edge skips both
    /// and highlights the words that differ.
    Replaced,

    /// The edge skips the old atom and highlights it as removed, or enters the old list and highlights its two
    /// delimiters as removed.
    NovelOld,

    /// The edge skips the new atom and highlights it as added, or enters the new list and highlights its two
    /// delimiters as added.
    NovelNew,
}

impl Edge {
    /// The cost of keeping an item unchanged, the cheapest edge, so that the search keeps every item unchanged that it
    /// can.
    const UNCHANGED: u32 = 1;

    /// The cost of keeping punctuation unchanged on top of [`Edge::UNCHANGED`], so that among two items that the search
    /// can't both keep, such as `bar` and `,` in `foo(1, bar)` and `foo(bar, 2)`, it keeps the word. It is less than
    /// [`Edge::NOVEL`], so that keeping punctuation is still cheaper than marking it as novel on both sides.
    const PUNCTUATION: u32 = 200;

    /// The cost of entering two lists with the same delimiters, which is more than keeping a whole list unchanged, so
    /// that the search prefers to keep a list whole, and far less than marking two delimiters as novel. difftastic
    /// 0.64 had 100 for it.
    const ENTER_UNCHANGED: u32 = 10;

    /// The most that a difference in depth between two items adds to the cost of keeping them unchanged or of entering
    /// them, so that the search prefers items at the same depth, as `foo(456)` rather than `foo(123)` inside an `if`
    /// for `foo(789)`, without making a long run of moved items more expensive than marking them all as novel.
    const MAX_DEPTH_COST: u32 = 40;

    /// The cost of marking an atom or a list's delimiters as novel. Keeping an item on both sides must be cheaper than
    /// marking it as removed on one side and added on the other, which costs twice this.
    const NOVEL: u32 = 300;

    /// The cost of replacing a comment or a string with one that resembles it, plus the percentage of their words
    /// that differ, at most 50. It is less than marking both as novel, which costs twice [`Edge::NOVEL`], so that the
    /// search compares the words of resembling comments and strings rather than marking them as novel. A pinned pair
    /// that doesn't resemble adds 100, which decides nothing, because the pair has no other edge.
    const REPLACED: u32 = 500;
}

/// A frame of the stack of lists that the search entered.
#[derive(Clone, Copy)]
struct Frame {
    entered: Entered,

    /// The frame below this one, or [`NONE`].
    below: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Entered {
    /// A list on each side, which the search entered together and keeps unchanged. Their delimiters are unchanged
    /// only if the search leaves both lists at the same time, after the same items, so it must leave them together.
    Both,

    /// Lists that the search entered on one side as novel since the last [`Entered::Both`]: this many on the old side
    /// and this many on the new side. It leaves each of them when its side reaches the list's end, without waiting
    /// for the other side, because the delimiters of a novel list have no counterpart.
    Either { old: u32, new: u32 },
}

/// The top of a stack, which decides which lists a vertex may leave, and so tells apart vertices at the same
/// positions. Vertices whose stacks differ further down are the same vertex, as in difftastic, which keeps the graph
/// small. The search then continues with the stack of the cheapest path that it found to the vertex.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Top {
    Empty,
    Both,

    Either {
        old: bool,
        new: bool,
    },

    /// The whole stack, when the search tells vertices apart by it.
    Stack(u32),
}

/// Items that the search kept unchanged: `len` items from `old` on the old side, and as many from `new` on the new
/// side.
#[derive(Clone, Copy)]
struct Kept {
    old: u32,
    new: u32,
    len: u32,
}

/// The item at `position` in `items`, unless the position is at the end of a list or at `end`.
fn item_at<'a>(items: &'a Items, position: u32, end: u32) -> Option<&'a Item> {
    (position < end)
        .then(|| &items.items[position as usize])
        .filter(|item| item.kind != ItemKind::End)
}

/// Collects the indices of the items of `items` within `range` that no other item in the range holds.
fn level(items: &Items, range: Range<u32>, level: &mut Vec<u32>) {
    level.clear();

    let mut index = range.start;
    while index < range.end {
        level.push(index);
        index = items.items[index as usize].next;
    }
}

/// Appends the byte ranges of the tokens of the item at `index` to `changed`: an atom, or the delimiters of a list.
/// An atom that spans lines is marked only within the line changes on its `side`, because its text on the unchanged
/// lines is the same on both sides.
fn mark(items: &Items, index: u32, line_changes: &Changes, side: Side, changed: &mut Vec<Range<usize>>) {
    let item = &items.items[index as usize];

    match item.kind {
        ItemKind::List => {
            let end = &items.items[item.next as usize - 1];
            changed.extend([item, end].into_iter().filter_map(Item::token_bytes));
        }
        ItemKind::Atom(_) | ItemKind::End => mark_token(items, item, line_changes, side, changed),
    }
}

/// Appends the byte ranges of all tokens of the items in `range` to `changed`, as [`mark`] does.
fn mark_all(items: &Items, range: Range<u32>, line_changes: &Changes, side: Side, changed: &mut Vec<Range<usize>>) {
    for item in &items.items[range.start as usize..range.end as usize] {
        mark_token(items, item, line_changes, side, changed);
    }
}

/// Appends the byte ranges of the token of `item` to `changed`, as [`mark`] does.
fn mark_token(items: &Items, item: &Item, line_changes: &Changes, side: Side, changed: &mut Vec<Range<usize>>) {
    let Some(bytes) = item.token_bytes() else {
        return;
    };
    if matches!(item.kind, ItemKind::Atom(_)) && items.text_at(&bytes).contains('\n') {
        changed.extend(line_changes.within(side, bytes));
    } else {
        changed.push(bytes);
    }
}

/// The index of the item of one side that the search kept unchanged with the item at `index` of the other side, given
/// the `kept` runs sorted by the old side, and `sides`, which gives a run's first item of the other side, its first
/// item of this side and its length.
fn kept_with(kept: &[Kept], sides: impl Fn(&Kept) -> (u32, u32, u32), index: u32) -> Option<u32> {
    // The runs don't overlap, and they are in the same order on both sides.
    let run = kept.partition_point(|run| sides(run).0 <= index).checked_sub(1)?;
    let (other_first, first, len) = sides(&kept[run]);

    (index < other_first + len).then(|| first + (index - other_first))
}

/// Whether keeping the old item at `old_index` unchanged with the new item at `new_index` would cross a run of `kept`,
/// sorted by the old side: the runs before the old item must lie before the new item, and those after it after it.
fn crosses(kept: &[Kept], old_index: u32, new_index: u32) -> bool {
    let after = kept.partition_point(|run| run.old <= old_index);

    kept[..after].last().is_some_and(|run| run.new + run.len > new_index)
        || kept.get(after).is_some_and(|run| run.new <= new_index)
}

/// The index of no vertex and of the empty stack.
const NONE: u32 = u32::MAX;
