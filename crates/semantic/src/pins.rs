//! The pins of a region: an item is free or pinned to a partner on the other side. The search may only keep a pinned
//! item unchanged with its partner, or compare the words of a pinned comment or string with those of its partner,
//! and may not mark it as novel.
//!
//! An item that lies outside the line changes, on an unchanged line, is the same text on both sides, so it is pinned
//! to the item at the same place in the other text: the line diff already decided which lines of the two texts are
//! the same, and the search must not pair such an item with another copy of its text. For example, when a line
//! `step();` is added before an identical line, the line diff shows the first copy as added and the second as
//! unchanged. Without pins, the search could keep the first copy unchanged and mark the second as novel, whose row is
//! a context row, so that the added row would show no highlight.
//!
//! In a large region, the pins also hold anchors: lists that occur once on each side, as patience diff keeps lines that
//! occur once on each side, which the search may only keep unchanged with each other. Dijkstra's algorithm visits every
//! vertex that is cheaper than the cheapest path, and every unchanged item adds to that cost, so a long run of
//! unchanged items, such as a block that moved into an `if`, leaves room for detours of novel items around every
//! position, and the search visits a band of vertices whose width grows with the length of the run. Anchors cut those
//! detours off.

use std::cmp::Reverse;
use std::ops::Range;

use rustc_hash::FxHashMap;

use crate::items::{ItemKind, Items};
use crate::scope::Changes;
use crate::search::Side;
use crate::{Budget, Failure, FallbackReason};

/// The pins of a region, with their buffers, which they keep from one region to the next.
#[derive(Default)]
pub(crate) struct Pins {
    /// For each item of the old side, the index of the new item that it is pinned to, or [`NONE`] if it is free.
    old_partners: Vec<u32>,

    /// For each item of the new side, the index of the old item that it is pinned to, or [`NONE`] if it is free.
    new_partners: Vec<u32>,

    /// Whether each list of the old side holds a pinned item.
    old_holds_pinned: Vec<bool>,

    /// Whether each list of the new side holds a pinned item.
    new_holds_pinned: Vec<bool>,

    /// The pairs of pinned items, in the order of the old side, which is also the order of the new side.
    pinned: Vec<(u32, u32)>,

    anchors: Anchors,
}

impl Pins {
    /// Pins the items of `old` and `new`, the two sides of a region whose texts differ by `line_changes`.
    ///
    /// An atom with text outside the line changes, on an unchanged line, is pinned to the atom that holds that text
    /// on the other side, such as a comment that gained a line to the comment that it became. Each part of the atom
    /// outside the line changes must lie in that one atom, and each part of that atom outside the line changes must
    /// lie in this atom, or tokens around the two atoms could pair across an unchanged line. A list whose start and
    /// end lie outside the line changes is pinned to the new list with the same start and end and the same
    /// delimiters, even when its items changed. Other items are free, because which copy of a repeated character,
    /// such as the `)` of `));`, is the same in both texts is a guess. So is punctuation after a closing delimiter on
    /// an unchanged line, such as the `;` of `});`, and an atom whose text is a delimiter on the other side, such as
    /// the `}` of Nix's `rec { … }`, which is a list's delimiter in `{ … }`.
    ///
    /// Fails with [`FallbackReason::ContextParsedDifferently`] when an atom on an unchanged line has no such partner,
    /// because the trees parse the same text differently.
    pub(crate) fn find(
        &mut self,
        old: &Items,
        new: &Items,
        line_changes: &Changes,
        budget: &mut Budget,
    ) -> Result<(), Failure> {
        for (partners, len) in [
            (&mut self.old_partners, old.items.len()),
            (&mut self.new_partners, new.items.len()),
        ] {
            partners.clear();
            partners.resize(len, NONE);
        }

        self.pinned.clear();

        let to_usize = |range: Range<u32>| range.start as usize..range.end as usize;
        // The items of each side are in the order of their spans' starts, and of their ends backwards for the same
        // start, and the places of one side map to the other in the same order, so one pass over both sides finds
        // the new list with the span at the same place as each old list.
        let key = |span: &Range<usize>| (span.start, Reverse(span.end));
        let mut new_cursor = 0;
        for (old_index, item) in (0..).zip(&old.items) {
            budget.tick()?;

            match item.kind {
                ItemKind::End => continue,
                ItemKind::Atom(_) => {
                    if let Some(new_index) = atom_partner(Side::Old, old, old_index, new, line_changes)?
                        && self.new_partners[new_index as usize] == NONE
                    {
                        self.pin(old_index, new_index);
                    }
                    continue;
                }
                ItemKind::List => {}
            }

            let span = to_usize(item.span(&old.items));
            let Some(new_span) = line_changes.new_range(&span) else {
                continue;
            };
            while new.items.get(new_cursor).is_some_and(|new_item| {
                new_item.kind == ItemKind::End || key(&to_usize(new_item.span(&new.items))) < key(&new_span)
            }) {
                new_cursor += 1;
            }

            let same_span = (new_cursor..new.items.len())
                .take_while(|&index| {
                    let new_item = &new.items[index];

                    new_item.kind == ItemKind::End || to_usize(new_item.span(&new.items)) == new_span
                })
                .find(|&index| old.same_delimiters(old_index, new, index as u32));

            if let Some(new_index) = same_span {
                self.pin(old_index, new_index as u32);
            }
        }

        // The pass over the old atoms pinned each new atom with text on an unchanged line to the old atom that holds
        // that text, so a free one has no such old atom.
        for (new_index, item) in (0..).zip(&new.items) {
            budget.tick()?;
            if matches!(item.kind, ItemKind::Atom(_))
                && self.new_partners[new_index as usize] == NONE
                && atom_partner(Side::New, new, new_index, old, line_changes)?.is_some()
            {
                return Err(FallbackReason::ContextParsedDifferently.into());
            }
        }

        holds_pinned(old, &self.old_partners, &mut self.old_holds_pinned);
        holds_pinned(new, &self.new_partners, &mut self.new_holds_pinned);
        let anchored = self.anchors.find(
            old,
            new,
            [&mut self.old_partners, &mut self.new_partners],
            [&self.old_holds_pinned, &self.new_holds_pinned],
            &self.pinned,
        );
        // The anchors are pinned items, so the lists that hold them hold pinned items now.
        if anchored {
            holds_pinned(old, &self.old_partners, &mut self.old_holds_pinned);
            holds_pinned(new, &self.new_partners, &mut self.new_holds_pinned);
        }

        Ok(())
    }

    fn pin(&mut self, old_index: u32, new_index: u32) {
        self.old_partners[old_index as usize] = new_index;
        self.new_partners[new_index as usize] = old_index;
        self.pinned.push((old_index, new_index));
    }

    /// The new item that the old item at `index` is pinned to.
    pub(crate) fn old_partner(&self, index: u32) -> Option<u32> {
        Some(self.old_partners[index as usize]).filter(|&partner| partner != NONE)
    }

    /// The old item that the new item at `index` is pinned to.
    pub(crate) fn new_partner(&self, index: u32) -> Option<u32> {
        Some(self.new_partners[index as usize]).filter(|&partner| partner != NONE)
    }

    /// Whether the search may enter the old list at `old` and the new list at `new` together, or compare the words of
    /// the old atom at `old` with those of the new atom at `new`: each is free or pinned to the other.
    pub(crate) fn may_pair(&self, old: u32, new: u32) -> bool {
        let old_partner = self.old_partners[old as usize];
        let new_partner = self.new_partners[new as usize];

        (old_partner == NONE || old_partner == new) && (new_partner == NONE || new_partner == old)
    }

    /// Whether the search may keep the old item at `old` and the new item at `new` unchanged as wholes: they may be
    /// paired, and they are pinned to each other or hold no pinned item.
    pub(crate) fn may_keep(&self, old: u32, new: u32) -> bool {
        self.may_pair(old, new)
            && (self.old_partner(old) == Some(new)
                || (!self.old_holds_pinned[old as usize] && !self.new_holds_pinned[new as usize]))
    }
}

/// The anchors of a large region, with their buffers.
#[derive(Default)]
struct Anchors {
    /// The number of candidate lists with each hash on each side, with the index of the last one on the new side.
    occurrences: FxHashMap<u64, Occurrences>,

    /// The candidate pairs of lists that occur once on each side, in the order of the old side.
    candidates: Vec<(u32, u32)>,

    /// The innermost pinned list that holds each item of the old side, or [`NONE`].
    old_pinned_parents: Vec<u32>,

    /// The innermost pinned list that holds each item of the new side, or [`NONE`].
    new_pinned_parents: Vec<u32>,
}

impl Anchors {
    /// The product of the numbers of items of the two sides below which a region has no anchors, so that the search
    /// finds the cheapest of all paths. The graph of such a region has a few times this many vertices at most, because
    /// a vertex is a pair of positions with one of a few tops of the stack.
    const MIN_REGION_PRODUCT: u64 = 1 << 16;

    /// The fewest items that an anchor spans, counting the list and its end, so that small lists that happen to occur
    /// once, such as `(x)`, don't pin the search.
    const MIN_ITEMS: u32 = 8;

    /// Pins anchors: lists of at least [`Anchors::MIN_ITEMS`] items that occur once on each side, which are free, hold
    /// only free items and lie in no other such list. It pins the longest sequence of them in the same order on both
    /// sides, without those that would cross one of the `pins` or lie in pinned lists that aren't pinned to each
    /// other, which the search couldn't reach. Returns whether it pinned any.
    fn find(
        &mut self,
        old: &Items,
        new: &Items,
        [old_partners, new_partners]: [&mut [u32]; 2],
        [old_holds_pinned, new_holds_pinned]: [&[bool]; 2],
        pins: &[(u32, u32)],
    ) -> bool {
        let product = old.items.len() as u64 * new.items.len() as u64;
        if product < Self::MIN_REGION_PRODUCT {
            return false;
        }

        let is_candidate = |items: &Items, partners: &[u32], holds_pinned: &[bool], index: u32| {
            let item = &items.items[index as usize];

            item.kind == ItemKind::List
                && item.next - index >= Self::MIN_ITEMS
                && partners[index as usize] == NONE
                && !holds_pinned[index as usize]
        };

        self.occurrences.clear();

        for index in
            (0..old.items.len() as u32).filter(|&index| is_candidate(old, old_partners, old_holds_pinned, index))
        {
            self.occurrences
                .entry(old.items[index as usize].hash)
                .or_default()
                .old_count += 1;
        }

        for index in
            (0..new.items.len() as u32).filter(|&index| is_candidate(new, new_partners, new_holds_pinned, index))
        {
            let occurrences = self.occurrences.entry(new.items[index as usize].hash).or_default();
            occurrences.new_count += 1;
            occurrences.new_index = index;
        }

        pinned_parents(old, old_partners, &mut self.old_pinned_parents);
        pinned_parents(new, new_partners, &mut self.new_pinned_parents);
        self.candidates.clear();
        // The outermost such lists on the old side pair with the outermost ones on the new side: when a list on the
        // new side holds the partner of an old list, its copy on the old side holds the old list. So the walk skips the
        // items of a candidate.
        let mut index = 0;
        while index < old.items.len() as u32 {
            let item = &old.items[index as usize];

            match self.occurrences.get(&item.hash) {
                Some(&Occurrences {
                    old_count: 1,
                    new_count: 1,
                    new_index,
                }) if is_candidate(old, old_partners, old_holds_pinned, index)
                    && self.reachable(old, new, old_partners, pins, index, new_index) =>
                {
                    self.candidates.push((index, new_index));
                    index = item.next;
                }
                _ => index += 1,
            }
        }

        let anchors = longest_increasing(&self.candidates);

        for &(old_index, new_index) in &anchors {
            old_partners[old_index as usize] = new_index;
            new_partners[new_index as usize] = old_index;
        }

        !anchors.is_empty()
    }

    /// Whether the search can keep the old list at `old_index` unchanged with the new list at `new_index` without
    /// breaking a pin: both lie in pinned lists that are pinned to each other, or in no pinned list, and the pins
    /// before and after the old list are before and after the new list.
    fn reachable(
        &self,
        old: &Items,
        new: &Items,
        old_partners: &[u32],
        pins: &[(u32, u32)],
        old_index: u32,
        new_index: u32,
    ) -> bool {
        let old_parent = self.old_pinned_parents[old_index as usize];
        let new_parent = self.new_pinned_parents[new_index as usize];
        if (old_parent == NONE) != (new_parent == NONE)
            || (old_parent != NONE && old_partners[old_parent as usize] != new_parent)
        {
            return false;
        }

        // The pins before the old list, last first, without the pinned lists that hold it.
        let following = pins.partition_point(|&(old_pin, _)| old_pin < old_index);
        let before = pins[..following]
            .iter()
            .rev()
            .find(|&&(old_pin, _)| old.items[old_pin as usize].next <= old_index);
        let after = pins.get(following..).and_then(|rest| {
            rest.iter()
                .find(|&&(old_pin, _)| old_pin >= old.items[old_index as usize].next)
        });

        before.is_none_or(|&(_, new_pin)| new.items[new_pin as usize].next <= new_index)
            && after.is_none_or(|&(_, new_pin)| new_pin >= new.items[new_index as usize].next)
    }
}

#[derive(Clone, Copy, Default)]
struct Occurrences {
    old_count: u32,
    new_count: u32,
    new_index: u32,
}

/// The atom of `other` that the atom at `index` of `items`, on `side`, must be pinned to: the atom that holds the parts
/// of it outside `line_changes`, or `None` when it has no such part or may stay free.
///
/// Fails with [`FallbackReason::ContextParsedDifferently`] when the parts lie in no atom or in different atoms, or
/// when that atom has a part outside the line changes that doesn't lie in this atom.
fn atom_partner(
    side: Side,
    items: &Items,
    index: u32,
    other: &Items,
    line_changes: &Changes,
) -> Result<Option<u32>, FallbackReason> {
    let item = &items.items[index as usize];
    let bytes = item.byte_range();
    let other_side = side.other();
    let mut parts = line_changes.outside(side, bytes.clone()).peekable();
    if parts.peek().is_none() || may_stay_free(side, items, index, other, line_changes) {
        return Ok(None);
    }

    let mut partner = None;
    for part in parts {
        let atom = line_changes
            .other_range(side, &part)
            .and_then(|other_part| other.atom_holding(&other_part))
            .ok_or(FallbackReason::ContextParsedDifferently)?;
        if partner.is_some_and(|partner| partner != atom) {
            return Err(FallbackReason::ContextParsedDifferently);
        }

        partner = Some(atom);
    }

    let partner = partner.ok_or(FallbackReason::ContextParsedDifferently)?;
    let partner_item = &other.items[partner as usize];
    let holds_partner = line_changes.outside(other_side, partner_item.byte_range()).all(|part| {
        line_changes
            .other_range(other_side, &part)
            .is_some_and(|this_part| bytes.start <= this_part.start && this_part.end <= bytes.end)
    });
    if !holds_partner || partner_item.kind != item.kind {
        return Err(FallbackReason::ContextParsedDifferently);
    }

    Ok(Some(partner))
}

/// Whether the atom at `index` of `items`, on `side`, stays free although it lies on an unchanged line, as
/// [`Pins::find`] describes: it, or the token at the same place on the other side, is punctuation after a closing
/// delimiter on the same line, or that token is a delimiter with the same text.
fn may_stay_free(side: Side, items: &Items, index: u32, other: &Items, line_changes: &Changes) -> bool {
    let item = &items.items[index as usize];
    let place = line_changes.other_place(side, item.bytes.start as usize);
    let Some(across) = place.and_then(|place| other.token_at(place)) else {
        return false;
    };
    let across_item = &other.items[across as usize];

    after_closing(items, index)
        || after_closing(other, across)
        || (!matches!(across_item.kind, ItemKind::Atom(_)) && other.text_of(across_item) == items.text_of(item))
}

/// Whether the item at `index` of `items` is punctuation right after a closing delimiter on the same line, such as the
/// `;` of `});`.
fn after_closing(items: &Items, index: u32) -> bool {
    let item = &items.items[index as usize];

    matches!(item.kind, ItemKind::Atom(_))
        && items.text_of(item).chars().all(|c| c.is_ascii_punctuation())
        && items.items[..index as usize]
            .iter()
            .rev()
            .find(|before| !before.bytes.is_empty())
            .is_some_and(|before| {
                before.kind == ItemKind::End
                    && !items
                        .text_at(&(before.bytes.end as usize..item.bytes.start as usize))
                        .contains('\n')
            })
}

/// Sets `holds_pinned` to whether each item of `items` holds an item that `partners` pins.
fn holds_pinned(items: &Items, partners: &[u32], holds_pinned: &mut Vec<bool>) {
    holds_pinned.clear();
    holds_pinned.resize(items.items.len(), false);
    // The items of a list come after it, so a backward walk knows whether they are pinned or hold pinned items.
    for index in (0..items.items.len()).rev() {
        let item = &items.items[index];
        if item.kind != ItemKind::List {
            continue;
        }

        let mut child = index + 1;
        let end = item.next as usize - 1;

        while child < end {
            if partners[child] != NONE || holds_pinned[child] {
                holds_pinned[index] = true;
                break;
            }

            child = items.items[child].next as usize;
        }
    }
}

/// Sets `parents` to the innermost list that `partners` pins and that holds each item of `items`, or [`NONE`].
fn pinned_parents(items: &Items, partners: &[u32], parents: &mut Vec<u32>) {
    parents.clear();
    parents.reserve(items.items.len());
    // The pinned lists that hold the current item, innermost last, each with the index after its end.
    let mut open: Vec<(u32, u32)> = Vec::new();
    for (index, item) in (0..).zip(&items.items) {
        while open.last().is_some_and(|&(_, end)| end <= index) {
            open.pop();
        }

        parents.push(open.last().map_or(NONE, |&(list, _)| list));

        if item.kind == ItemKind::List && partners[index as usize] != NONE {
            open.push((index, item.next));
        }
    }
}

/// The longest subsequence of `pairs` whose new indices increase, as patience sorting finds it.
fn longest_increasing(pairs: &[(u32, u32)]) -> Vec<(u32, u32)> {
    // `tails[length - 1]` is the index of the pair that ends the subsequence of that length with the smallest new
    // index so far, and `previous` holds the pair before each pair in its subsequence.
    let mut tails: Vec<usize> = Vec::new();
    let mut previous = vec![None; pairs.len()];
    for (index, &(_, new_index)) in pairs.iter().enumerate() {
        let length = tails.partition_point(|&tail| pairs[tail].1 < new_index);
        previous[index] = length.checked_sub(1).map(|before| tails[before]);

        if length == tails.len() {
            tails.push(index);
        } else {
            tails[length] = index;
        }
    }

    let mut subsequence = Vec::with_capacity(tails.len());
    let mut next = tails.last().copied();
    while let Some(index) = next {
        subsequence.push(pairs[index]);
        next = previous[index];
    }

    subsequence.reverse();

    subsequence
}

/// The partner of a free item.
const NONE: u32 = u32::MAX;
