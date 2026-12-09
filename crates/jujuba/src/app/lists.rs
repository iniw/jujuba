//! The lists, each of which collects items from across the tree, as the quickfix list of an editor does: the comments,
//! the descriptions and hunks that aren't reviewed, the matches of a search, and the evolution of a commit.
//!
//! A list is a cursor over the tree rather than a selection of its own: each move of the cursor sets the one selection
//! to the node of the item at its head, so the panes show it as they show any selection, without a key to go there. The
//! items between the cursor's anchor and its head are the list's selected items, which `r`, `y` and `d` act on. The
//! items of the evolution list are the entries of a commit's evolution, each of which selects the commit as that entry
//! shows it. A list can open over another one, and "the open list" in the app means the innermost one, which the keys
//! move. `esc` leaves the innermost list and returns to where it opened: the selection and the list panel from before,
//! and the list under it. `enter` leaves every list with the selection where the innermost one put it. A list without
//! items is open as any list is: it opens without items, and it stays open when it loses its last item.
//!
//! A list has no items of its own: the open lists, the lists under them and the list panel all read the items of a kind
//! from where the review keeps them, such as the order of the comments. When those change, the places and the cursors
//! of the lists of that kind move to the same items, as [`App::carry_lists`] describes.
//!
//! The list panel shows the open list, or else the last list that was open, on the item that it was left on.

use std::{
    cell::Cell,
    collections::{HashMap, HashSet, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    iter,
    ops::Range,
};

use itertools::Itertools as _;
use keymap::{Action, ListKind};
use model::{ChangeId, HunkId, RepoPath};
use outline::{EntryKey, Key, Level, Moved, Movement, Node, Part, Tree};
use repo::{EntryId, EvolutionEntry};
use review::CommentId;
use serde::{Deserialize, Serialize};
use strum::IntoEnumIterator as _;

use crate::{
    app::{
        App, ReviewProgress, SavedSelection, SearchMatch, Selection,
        marks::unreviewed_in_commit,
        models::{Columns, ListRow},
        notice::{Emptied, Info},
        search::MatchPlace,
        text::age,
    },
    commits::{CommitModel, DiffKey, Revision},
};

/// The place of each kind of list, and what the list panel shows. The mode stack holds the open lists, each with its
/// list mode. A list that closes loses its anchor and where it returns to, but its place stays here, so it opens again
/// on the same item.
#[derive(Default)]
pub(crate) struct Lists {
    places: ListPlaces,

    /// The kind of the last list that was open, which the list panel shows while no list is open.
    shown_kind: ListKind,

    /// The commit whose evolution the evolution list lists: the one that it last opened on.
    evolution: Option<ChangeId>,

    /// The age labels of the last measured evolution.
    evolution_ages: Cell<Option<EvolutionAges>>,

    /// For each kind of list, the revision and the number of the items that its places and cursors are on, which
    /// tells when the items changed under them.
    carried: [(Option<Revision>, usize); 4],
}

#[derive(Clone, Copy)]
struct EvolutionAges {
    revision: Option<Revision>,
    measured_at: i128,
    expires_at: i128,
    fingerprint: u64,
}

/// An open list, which the mode stack holds with its kind: the anchor of its cursor, and where the user was when it
/// opened. The head of its cursor is the place of its kind in [`ListPlaces`].
pub(crate) struct OpenList {
    /// The item at the other end of the cursor from the head.
    anchor: ListPlace,

    /// Where the user was when the list opened, which `esc` returns to.
    under: UnderList,
}

/// Where the user was when a list opened, which `esc` returns to: the selection and the place of the list's kind. The
/// list's cursor moves the selection and the place, so the list keeps them as they were.
pub(super) struct UnderList {
    selection: SavedSelection,
    place: ListPlace,
}

/// The descriptions and hunks of the stack's tree that aren't reviewed, in review order, as `r` goes through them. They
/// are kept for each commit, so that a mark or a new diff finds them again in its commit alone.
#[derive(Default)]
pub(crate) struct Unreviewed {
    /// For each commit of the stack, in the order of the stack, the revision of the commit that its items were found
    /// in, and its items.
    commits: Vec<(Revision, Vec<ReviewTarget>)>,

    /// The index among the items of the first item of each commit, in review order, from the oldest commit, followed by
    /// the number of items.
    starts: Vec<usize>,

    /// The revision of the items, which changes when they do.
    revision: Revision,
}

impl Unreviewed {
    /// Finds the items again in the commits of `tree`, whose models are `commits`, that changed since they were last
    /// found, or whose changes are among `marks_changed`, the changes whose marks changed.
    pub(super) fn update(
        &mut self,
        tree: &Tree<HunkId>,
        commits: &[CommitModel],
        marks: &review::Marks,
        progress: &ReviewProgress,
        marks_changed: &HashSet<ChangeId>,
    ) {
        let is_current = marks_changed.is_empty()
            && self.commits.len() == commits.len()
            && iter::zip(&self.commits, commits).all(|((revision, _), commit)| *revision == commit.revision());
        if is_current {
            return;
        }

        let mut old: HashMap<Revision, Vec<ReviewTarget>> = self.commits.drain(..).collect();
        let mut changed = false;
        self.commits = iter::zip(commits, tree.root().children())
            .map(|(commit, node)| {
                let kept = old
                    .remove(&commit.revision())
                    .filter(|_| !marks_changed.contains(&commit.change));
                let items = kept.unwrap_or_else(|| {
                    let items = unreviewed_in_commit(node, commits, marks, progress)
                        .filter_map(ReviewTarget::of)
                        .collect_vec();
                    changed = true;

                    items
                });

                (commit.revision(), items)
            })
            .collect();
        // The commits that the stack lost took their items with them.
        if !changed && old.is_empty() {
            return;
        }

        self.starts.clear();
        self.starts.push(0);

        for (_, items) in self.commits.iter().rev() {
            let start = self.starts.last().copied().unwrap_or(0);
            self.starts.push(start + items.len());
        }

        self.revision = Revision::next();
    }

    /// The number of items.
    pub(crate) fn len(&self) -> usize {
        self.starts.last().copied().unwrap_or(0)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The item at `index`, in review order, with the index of its commit in the stack.
    pub(crate) fn get(&self, index: usize) -> Option<(usize, &ReviewTarget)> {
        let order = self.starts.partition_point(|&start| start <= index).checked_sub(1)?;
        let commit = self.commits.len().checked_sub(order + 1)?;
        let (_, items) = &self.commits[commit];

        Some((commit, items.get(index - self.starts[order])?))
    }

    /// The items, in review order, each with the index of its commit in the stack.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (usize, &ReviewTarget)> {
        (self.commits.iter().enumerate().rev())
            .flat_map(|(commit, (_, items))| items.iter().map(move |item| (commit, item)))
    }

    /// The index of the item with the key `key`, looked for among the items of the commits of its change alone.
    fn index_of(&self, key: &ItemKey) -> Option<usize> {
        let change = match key {
            ItemKey::Description(change) | ItemKey::Hunk(HunkRef { change, .. }) => change,
            ItemKey::Comment(_) | ItemKey::Match(_) | ItemKey::Evolution { .. } => return None,
        };

        (0..)
            .zip(self.commits.iter().rev())
            .filter(|(_, (_, items))| items.first().is_some_and(|item| item.change() == change))
            .find_map(|(order, (_, items))| {
                let index = items.iter().position(|item| item.has_key(key))?;

                Some(self.starts[order] + index)
            })
    }
}

/// The columns of the list panel, measured over all items of its list, so that they keep their widths while the list
/// scrolls. The columns of the unreviewed list are measured for each commit and each file, and again only for what
/// changed, so that a frame doesn't format every item of a list of thousands.
#[derive(Default)]
pub(crate) struct ListPanelRows {
    /// The fingerprint of what the rows showed that the columns were measured for, as
    /// [`rows_fingerprint`](App::rows_fingerprint) takes it.
    content: Option<u64>,

    /// For each commit of the stack, the columns of the rows of its description and its hunks in the unreviewed list.
    /// Marks don't change them, and a reload measures them again only for the commits that changed.
    commits: Vec<CommitRows>,

    /// The widest unreviewed columns and the document revision that produced them.
    unreviewed: Option<(Revision, Columns)>,

    columns: Columns,
}

/// The items of the list of a kind, as the review has them now.
#[derive(Clone, Copy)]
pub(crate) enum ListItems<'a> {
    /// The comments, in the order of [`Comments::order`](super::Comments::order).
    Comments(&'a [CommentId]),

    Unreviewed(&'a Unreviewed),
    Search(&'a [SearchMatch]),

    /// The evolution entries of the commit of `change`, newest first, or `None` until a worker listed them. Without
    /// a change, before the list was open, the list is empty.
    Evolution {
        change: Option<&'a ChangeId>,
        entries: Option<&'a [EvolutionEntry]>,
    },
}

impl ListItems<'_> {
    pub(crate) fn len(self) -> usize {
        match self {
            Self::Comments(ids) => ids.len(),
            Self::Unreviewed(unreviewed) => unreviewed.len(),
            Self::Search(matches) => matches.len(),
            Self::Evolution { entries, .. } => entries.map_or(0, <[_]>::len),
        }
    }

    pub(crate) fn is_empty(self) -> bool {
        self.len() == 0
    }

    /// The item at `index`, if the list has one there.
    pub(crate) fn get(self, index: usize) -> Option<ListItem> {
        match self {
            Self::Comments(ids) => ids.get(index).copied().map(ListItem::Comment),
            Self::Unreviewed(unreviewed) => unreviewed.get(index).map(|(commit, target)| ListItem::Unreviewed {
                commit,
                target: target.clone(),
            }),
            Self::Search(matches) => matches.get(index).cloned().map(ListItem::Match),
            Self::Evolution { change, entries } => Some(ListItem::Evolution {
                change: change?.clone(),
                entry: entries?.get(index)?.id().clone(),
            }),
        }
    }
}

/// The innermost open list: its items and its cursor.
#[derive(Clone, Copy)]
pub(crate) struct ListRef<'a> {
    kind: ListKind,
    items: ListItems<'a>,
    anchor: usize,
    head: usize,
}

impl<'a> ListRef<'a> {
    pub(crate) fn kind(&self) -> ListKind {
        self.kind
    }

    /// The index of the item at the head of the cursor.
    pub(crate) fn head_index(&self) -> usize {
        self.head
    }

    /// The item at the head of the cursor, unless the list is empty.
    pub(crate) fn head(&self) -> Option<ListItem> {
        self.items.get(self.head)
    }

    /// The indices of the selected items, which are none in a list without items.
    pub(crate) fn selected_range(&self) -> Range<usize> {
        let len = self.items.len();
        let (first, last) = (self.anchor.min(self.head), self.anchor.max(self.head));

        first.min(len)..(last + 1).min(len)
    }

    /// The selected items, in order.
    pub(crate) fn selected(&self) -> impl Iterator<Item = ListItem> + 'a {
        let items = self.items;

        self.selected_range().filter_map(move |index| items.get(index))
    }

    /// The selected comments of the comments list, in order, or none in another list.
    pub(crate) fn selected_comments(&self) -> &'a [CommentId] {
        match self.items {
            ListItems::Comments(ids) => &ids[self.selected_range()],
            ListItems::Unreviewed(_) | ListItems::Search(_) | ListItems::Evolution { .. } => &[],
        }
    }

    /// The indices of the items from `distance` before the head to `distance` after it.
    fn near_head(&self, distance: usize) -> Range<usize> {
        let len = self.items.len();

        self.head.saturating_sub(distance).min(len)..(self.head + distance + 1).min(len)
    }
}

/// An item of a list, by the keys that find it: a node of the tree, or a version of a commit.
#[derive(Clone, Debug, PartialEq, Hash)]
pub enum ListItem {
    Comment(CommentId),

    /// `target`, of the commit at the index `commit` of the stack, which tells apart the copies of a divergent
    /// change that `target` names by the same change.
    Unreviewed {
        commit: usize,
        target: ReviewTarget,
    },

    Match(SearchMatch),

    /// The version `entry` of the commit of `change`, an entry of its evolution.
    Evolution {
        change: ChangeId,
        entry: EntryId,
    },
}

impl ListItem {
    pub(crate) fn comment(&self) -> Option<CommentId> {
        match self {
            Self::Comment(id) => Some(*id),
            Self::Unreviewed { .. } | Self::Match(_) | Self::Evolution { .. } => None,
        }
    }
}

/// A unit that `r` marks and that the unreviewed list holds: a description or a hunk, by the keys that find it in a
/// tree.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ReviewTarget {
    /// The description of the commit of the change.
    Description(ChangeId),

    Hunk(HunkRef),
}

impl ReviewTarget {
    /// The commit of the target.
    pub(super) fn change(&self) -> &ChangeId {
        match self {
            Self::Description(change) | Self::Hunk(HunkRef { change, .. }) => change,
        }
    }

    /// The key that finds the target among the items of a later tree.
    pub(super) fn key(&self) -> ItemKey {
        match self {
            Self::Description(change) => ItemKey::Description(change.clone()),
            Self::Hunk(hunk) => ItemKey::Hunk(hunk.clone()),
        }
    }

    /// What `node`, the hunk of a description or of a file, is, or `None` for another node.
    fn of(node: Node<'_, HunkId>) -> Option<Self> {
        let Key::Commit(change) = node.ancestor(Level::Commit)?.key() else {
            return None;
        };

        match (node.ancestor(Level::Entry)?.key(), node.key()) {
            (Key::Entry(EntryKey::Description(_)), Key::Hunk(_)) => Some(Self::Description(change.clone())),
            (Key::Entry(EntryKey::File(path)), Key::Hunk(id)) => Some(Self::Hunk(HunkRef {
                change: change.clone(),
                path: path.clone(),
                hunk: *id,
            })),
            _ => None,
        }
    }

    /// Whether `key` is the key of the target, which [`key`](Self::key) gives, without building that key.
    fn has_key(&self, key: &ItemKey) -> bool {
        match (self, key) {
            (Self::Description(change), ItemKey::Description(other)) => change == other,
            (Self::Hunk(hunk), ItemKey::Hunk(other)) => hunk == other,
            _ => false,
        }
    }
}

/// Where a list is: the key of the item at its head, and its index, which the list goes to when the item is gone. It
/// outlasts the list's closing, a reload and a restart, and the list opens at it again.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ListPlace {
    pub(crate) item: Option<ItemKey>,
    pub(crate) index: usize,
}

/// The key of an item, which finds it among the items of a later tree. A match is kept by its place, because a reload
/// changes the indices of the nodes that a match names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum ItemKey {
    Comment(#[serde(with = "comment_id")] CommentId),
    Hunk(HunkRef),
    Match(MatchPlace),

    /// The description of the commit of the change.
    Description(ChangeId),

    /// The version `entry` of the commit of `change`.
    Evolution {
        change: ChangeId,
        entry: EntryId,
    },
}

/// The place of each kind of list.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ListPlaces {
    comments: ListPlace,
    unreviewed: ListPlace,
    search: ListPlace,
    evolution: ListPlace,
}

impl ListPlaces {
    pub(super) fn get(&self, kind: ListKind) -> &ListPlace {
        match kind {
            ListKind::Comments => &self.comments,
            ListKind::Unreviewed => &self.unreviewed,
            ListKind::Search => &self.search,
            ListKind::Evolution => &self.evolution,
        }
    }

    pub(super) fn get_mut(&mut self, kind: ListKind) -> &mut ListPlace {
        match kind {
            ListKind::Comments => &mut self.comments,
            ListKind::Unreviewed => &mut self.unreviewed,
            ListKind::Search => &mut self.search,
            ListKind::Evolution => &mut self.evolution,
        }
    }
}

/// What the list panel shows: the items of a list, the item that the list is on or was left on, and the selected items
/// while the list is open.
pub(crate) struct PanelList<'a> {
    pub(crate) kind: ListKind,
    pub(crate) items: ListItems<'a>,

    /// The index of the head's item, or `None` without items.
    pub(crate) head: Option<usize>,

    /// The selected items, or `None` while the list is closed.
    pub(crate) selected: Option<Range<usize>>,
}

/// A hunk, by the keys that find it in a tree.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HunkRef {
    pub change: ChangeId,
    pub path: RepoPath,
    pub hunk: HunkId,
}

impl App {
    /// The innermost open list, with its items and its cursor.
    pub(crate) fn list(&self) -> Option<ListRef<'_>> {
        let (kind, list) = self.modes.list()?;

        Some(ListRef {
            kind,
            items: self.list_items(kind),
            anchor: list.anchor.index,
            head: self.lists.places.get(kind).index,
        })
    }

    /// The items of the list of `kind`.
    pub(crate) fn list_items(&self, kind: ListKind) -> ListItems<'_> {
        match kind {
            ListKind::Comments => ListItems::Comments(self.comments.order()),
            ListKind::Unreviewed => ListItems::Unreviewed(&self.unreviewed),
            ListKind::Search => ListItems::Search(self.search_matches()),
            ListKind::Evolution => {
                let change = self.lists.evolution.as_ref();

                ListItems::Evolution {
                    change,
                    entries: change
                        .and_then(|change| self.evolution_entries(change))
                        .map(|entries| &**entries),
                }
            }
        }
    }

    /// Sets the selection to the node of the innermost open list's head, as far as the tree has it. The unreviewed list
    /// carries over the evolution entry that the panes show, as [`carrying_entry`](Self::carrying_entry) does for the
    /// keys that move the selection.
    pub(super) fn select_list_head(&mut self) {
        let Some(list) = self.list() else {
            return;
        };
        let kind = list.kind();
        let Some(selection) = list.head().and_then(|item| self.item_selection(&item)) else {
            return;
        };
        self.selection = match kind {
            ListKind::Unreviewed => self.carrying_entry(selection),
            _ => selection,
        };
    }

    /// The selection of `item`: its node, as far as the tree has it, or a version of a commit, which selects the commit
    /// in that version. A comment on a range of several commits selects the range, with the node that it is on there,
    /// and a match of a search stays in the range that the search looks through.
    pub(super) fn item_selection(&self, item: &ListItem) -> Option<Selection> {
        match self.searched_item(item) {
            ListItem::Evolution { change, entry } => self.entry_selection(change, entry),
            ListItem::Match(found) => match self.match_part(found) {
                Some(part) => self.matches_selection(part),
                // The search's document is gone, which the selection of its range brings back.
                None => self.search_scope_selection(),
            },
            ListItem::Comment(id) => self.comment_selection(*id),
            ListItem::Unreviewed { commit, target } => {
                Some(self.stack_part_selection(self.target_node(*commit, target).map(Part::Node)?))
            }
        }
    }

    /// Moves the open list's cursor, as [`go`] describes, and returns what the movement did, or `None` while no list is
    /// open or when the movement means nothing in a list.
    pub(super) fn go_in_list(&mut self, movement: Movement, wraps: bool) -> Option<Moved> {
        let extending = self.modes.extending().is_some();

        self.change_list(|len, anchor, head| go(len, anchor, head, movement, extending, wraps))?
    }

    /// Puts the open list's cursor on every item.
    pub(super) fn select_all_in_list(&mut self) {
        self.change_list(|len, anchor, head| {
            if let Some(last) = len.checked_sub(1) {
                (*anchor, *head) = (0, last);
            }
        });
    }

    /// The node or the folder of `item` in the stack's tree, or in the search's document for a match, if the tree has
    /// it.
    pub(crate) fn item_part(&self, item: &ListItem) -> Option<Part<'_, HunkId>> {
        match item {
            ListItem::Comment(id) => self.comment_item_part(*id),
            ListItem::Unreviewed { commit, target } => self.target_node(*commit, target).map(Part::Node),
            ListItem::Match(found) => self.match_part(found),
            ListItem::Evolution { .. } => None,
        }
    }

    /// The key that finds `item` among the items of a later tree.
    pub(super) fn item_key(&self, item: &ListItem) -> Option<ItemKey> {
        match item {
            ListItem::Comment(id) => Some(ItemKey::Comment(*id)),
            ListItem::Unreviewed { target, .. } => Some(target.key()),
            ListItem::Match(found) => self.match_key(found),
            ListItem::Evolution { change, entry } => Some(ItemKey::Evolution {
                change: change.clone(),
                entry: entry.clone(),
            }),
        }
    }

    /// Carries the places and the cursors of the lists of every kind whose items changed since to the items as they
    /// are now. Each place and cursor stays on its item, and where the item is gone, as after the user marked the
    /// selected items reviewed, the head goes to the first item after the selected ones that stays, and the anchor to
    /// the head. The innermost open list then selects its head's item, and says so when it lost its last item. The
    /// matches of a new query go to the query's destination instead, once they are all known.
    pub(super) fn carry_lists(&mut self) {
        for kind in ListKind::iter() {
            let revision = self.items_revision(kind);
            if self.lists.carried[kind as usize].0 == revision
                || (kind == ListKind::Search && self.has_search_destination())
            {
                continue;
            }

            let items = self.list_items(kind);
            let (len, old_len) = (items.len(), self.lists.carried[kind as usize].1);

            let place = self.lists.places.get(kind);
            let innermost = self.list().filter(|list| list.kind == kind);
            // The items keep their order, so the first item after the selected ones that stays takes the index of the
            // first selected one.
            let fallback = self
                .modes
                .lists()
                .rfind(|&(open, _)| open == kind)
                .map_or(place.index, |(_, list)| list.anchor.index.min(place.index));
            let mut head = self.carried(items, place, fallback);
            let mut cursors = self
                .modes
                .lists()
                .map(|(open, list)| {
                    (open == kind).then(|| {
                        (
                            self.carried(items, &list.anchor, head.index),
                            self.carried(items, &list.under.place, list.under.place.index),
                        )
                    })
                })
                .collect_vec();
            // The cursor of an open list is on the items that it shows, whose keys it keeps.
            let is_open = cursors.iter().any(Option::is_some);

            if is_open && len > 0 {
                let key = |index: usize| items.get(index).and_then(|item| self.item_key(&item));
                head.item = key(head.index);

                for (anchor, _) in cursors.iter_mut().flatten() {
                    anchor.item = key(anchor.index);
                }
            }

            let reselects = innermost.is_some() && head.item != place.item;
            let emptied = innermost.is_some() && len == 0 && old_len > 0;

            self.lists.carried[kind as usize] = (revision, len);
            *self.lists.places.get_mut(kind) = head;

            for ((_, list), cursor) in iter::zip(self.modes.lists_mut(), cursors) {
                if let Some((anchor, under)) = cursor {
                    (list.anchor, list.under.place) = (anchor, under);
                }
            }

            if reselects {
                self.select_list_head();
            }

            match kind {
                ListKind::Comments if emptied => self.notify(Info::Emptied(Emptied::Comments)),
                ListKind::Unreviewed if emptied => self.notify(Info::Emptied(Emptied::Review)),
                _ => {}
            }
        }
    }

    /// The nodes of the open list's items from `distance` before the head to `distance` after it, which a key or two
    /// shows next.
    pub(super) fn list_nodes_near_head(&self, distance: usize) -> impl Iterator<Item = Node<'_, HunkId>> {
        self.list()
            .into_iter()
            .flat_map(move |list| list.near_head(distance).filter_map(move |index| list.items.get(index)))
            .filter_map(|item| Some(self.item_part(&item)?.node()))
    }

    /// Opens the list of `kind` at its place, on the item that it was left on, or the nearest one if it is gone, over
    /// the open list, and selects the item's node. The list returns to `under`, except that it replaces an open list of
    /// the same kind on top, and returns to where that one opened.
    pub(super) fn open_list(&mut self, kind: ListKind, under: UnderList) {
        let items = self.list_items(kind);
        let place = self.lists.places.get(kind);
        let mut place = self.carried(items, place, place.index);

        if !items.is_empty() {
            place.item = items.get(place.index).and_then(|item| self.item_key(&item));
        }

        *self.lists.places.get_mut(kind) = place.clone();

        self.modes.open_list(kind, |replaced| OpenList {
            anchor: place,
            under: replaced.map_or(under, |list| list.under),
        });
        self.lists.shown_kind = kind;
        // A new query's list selects nothing until it goes to the query's destination.
        if kind == ListKind::Search && self.has_search_destination() {
            return;
        }

        self.select_list_head();
    }

    /// Where the user is, which the list of `kind` returns to if it opens now.
    pub(super) fn under_list(&self, kind: ListKind) -> UnderList {
        UnderList {
            selection: self.saved(&self.selection),
            place: self.lists.places.get(kind).clone(),
        }
    }

    /// Leaves the open list, back to what it opened over: the selection, the list's place, and any list still open
    /// under it. When no list remains open, the list panel keeps showing the list that was just active.
    pub(super) fn leave_list(&mut self) {
        let Some((kind, OpenList { under, .. })) = self.modes.leave_list() else {
            return;
        };

        self.selection = self.restored(&under.selection);

        if let Some(outer) = self.list() {
            self.lists.shown_kind = outer.kind();
        }

        *self.lists.places.get_mut(kind) = under.place;
    }

    /// The anchor of the innermost open list's cursor, as a place among its items.
    pub(super) fn list_anchor(&self) -> Option<&ListPlace> {
        self.modes.list().map(|(_, list)| &list.anchor)
    }

    /// Moves the anchor of the innermost open list's cursor to `anchor`, a place among its items, or the nearest item,
    /// which selects the items between it and the head.
    pub(super) fn set_list_anchor(&mut self, anchor: &ListPlace) {
        let Some(kind) = self.list().map(|list| list.kind) else {
            return;
        };
        let items = self.list_items(kind);
        let anchor = self.carried(items, anchor, anchor.index);

        if let Some((_, list)) = self.modes.list_mut() {
            list.anchor = anchor;
        }
    }

    /// Makes `place` the place of the search list, and puts the cursor of the search list on it while
    /// that list is the innermost open list, which selects its match.
    pub(super) fn go_to_search_place(&mut self, place: ListPlace) {
        let item = self.list_items(ListKind::Search).get(place.index);
        let Some((ListKind::Search, list)) = self.modes.list_mut() else {
            *self.lists.places.get_mut(ListKind::Search) = place;
            return;
        };
        list.anchor = place.clone();
        *self.lists.places.get_mut(ListKind::Search) = place;

        if let Some(selection) = item.and_then(|item| self.item_selection(&item)) {
            self.selection = selection;
        }
    }

    /// The fingerprint of what the rows of the list of `kind` show: the list's items and the revisions of everything
    /// that the rows show. The columns of the list panel and a search of the list are made again when it changes.
    pub(super) fn rows_fingerprint(&self, kind: ListKind) -> u64 {
        let mut hasher = DefaultHasher::new();
        kind.hash(&mut hasher);
        self.items_revision(kind).hash(&mut hasher);
        // The change IDs, hunks, descriptions and line counts of the commits.
        self.stack_document.revision().hash(&mut hasher);
        // The comments and their places.
        self.comments.all_revision().hash(&mut hasher);
        // The counts of the progress, which change with the marks, such as of the reviewed version that the evolution
        // marks.
        self.progress.revision().hash(&mut hasher);

        if kind == ListKind::Evolution {
            self.evolution_age_fingerprint().hash(&mut hasher);
        }

        hasher.finish()
    }

    /// Measures the age labels again when the listed entries change or a label could change.
    fn evolution_age_fingerprint(&self) -> u64 {
        let revision = self.items_revision(ListKind::Evolution);
        let now = self.now.timestamp;
        let measured_at = now.as_nanosecond();
        if let Some(ages) = self.lists.evolution_ages.get()
            && ages.revision == revision
            && (ages.measured_at..ages.expires_at).contains(&measured_at)
        {
            return ages.fingerprint;
        }

        let entries = self
            .lists
            .evolution
            .as_ref()
            .and_then(|change| self.evolution_entries(change));
        let mut expires_at = i128::MAX;
        let mut hasher = DefaultHasher::new();
        for date in entries
            .into_iter()
            .flat_map(|entries| entries.iter())
            .filter_map(|entry| entry.timestamp.as_ref())
        {
            let then = date.timestamp();
            let age_label = age(then, now);
            age_label.fieldwise().hash(&mut hasher);
            const MINUTE: i128 = 60_000_000_000;
            const HOUR: i128 = 60 * MINUTE;
            const DAY: i128 = 24 * HOUR;
            let period = if age_label.get_years() != 0 || age_label.get_months() != 0 || age_label.get_days() != 0 {
                // A calendar calculation uses both the UTC date and the timestamp's time of day.
                expires_at = expires_at.min((measured_at.div_euclid(DAY) + 1) * DAY);

                DAY
            } else if age_label.get_hours() != 0 {
                HOUR
            } else {
                MINUTE
            };

            let start = then.as_nanosecond();
            let age = (measured_at - start).max(0);
            expires_at = expires_at.min(start + (age / period + 1) * period);
        }

        let fingerprint = hasher.finish();
        self.lists.evolution_ages.set(Some(EvolutionAges {
            revision,
            measured_at,
            expires_at,
            fingerprint,
        }));

        fingerprint
    }

    /// Measures the columns of the list panel again if what its rows show changed.
    pub(super) fn measure_list_panel_columns(&mut self) {
        let kind = self.list_panel_kind();
        let content = self.rows_fingerprint(kind);
        if self.list_panel_rows.content == Some(content) {
            return;
        }

        self.list_panel_rows.columns = if kind == ListKind::Unreviewed {
            let revision = self.stack_document.revision();

            if self
                .list_panel_rows
                .unreviewed
                .as_ref()
                .is_none_or(|(measured, _)| *measured != revision)
            {
                self.update_unreviewed_rows();
                let columns = Columns::widest(self.list_panel_rows.commits.iter().map(|rows| &rows.columns));
                self.list_panel_rows.unreviewed = Some((revision, columns));
            }

            self.list_panel_rows
                .unreviewed
                .as_ref()
                .expect("the columns were measured")
                .1
                .clone()
        } else {
            let items = self.list_items(kind);

            Columns::of((0..items.len()).filter_map(|index| ListRow::at(self, items, index).map(|(_, row)| row)))
        };
        self.list_panel_rows.content = Some(content);
    }

    /// Measures the columns of the rows of the unreviewed list again for the commits that changed since they were
    /// measured, and in those, for the files whose diffs changed.
    fn update_unreviewed_rows(&mut self) {
        let commits = &self.stack_document.commits;
        let made = &mut self.list_panel_rows.commits;
        if made.len() == commits.len()
            && iter::zip(&*made, commits).all(|(rows, model)| rows.revision == model.revision())
        {
            return;
        }

        // A commit that changed keeps the columns of the files whose diffs it shows as before.
        let mut old: HashMap<ChangeId, CommitRows> = made.drain(..).map(|rows| (rows.change.clone(), rows)).collect();
        made.extend(commits.iter().map(|model| {
            let mut old_files = match old.remove(&model.change) {
                Some(old) if old.revision == model.revision() => return old,
                Some(old) => old.files,
                None => HashMap::new(),
            };

            // A file whose diff isn't known yet has no rows.
            let mut files = HashMap::with_capacity(model.files().len());
            files.extend(
                model
                    .files()
                    .iter()
                    .filter(|file| file.diff.shape().is_some())
                    .map(|file| {
                        let key = (file.shown_key().clone(), model.details.change_id_prefix_len);
                        let columns = old_files
                            .remove(&key)
                            .unwrap_or_else(|| Columns::of([ListRow::hunk(&model.change, Some(model), &file.path)]));

                        (key, columns)
                    }),
            );
            let description = Columns::of([ListRow::description(&model.change, Some(model))]);

            CommitRows {
                change: model.change.clone(),
                revision: model.revision(),
                columns: Columns::widest(iter::once(&description).chain(files.values())),
                files,
            }
        }));
    }

    /// The columns of the list panel, measured over all items of its list.
    pub(crate) fn list_panel_columns(&self) -> &Columns {
        &self.list_panel_rows.columns
    }

    /// The kind of the list that the list panel shows: the open list's, or else the last list's that was open.
    pub(crate) fn list_panel_kind(&self) -> ListKind {
        self.list().map_or(self.lists.shown_kind, |list| list.kind())
    }

    /// The commit whose evolution the evolution list lists, while an evolution list is open or the list panel shows it.
    pub(crate) fn evolution_list_change(&self) -> Option<&ChangeId> {
        let shows = self.list_panel_kind() == ListKind::Evolution
            || self.modes.lists().any(|(kind, _)| kind == ListKind::Evolution);

        self.lists.evolution.as_ref().filter(|_| shows)
    }

    /// Makes the evolution list list the evolution of the commit of `change`.
    pub(super) fn set_evolution_list_change(&mut self, change: ChangeId) {
        self.lists.evolution = Some(change);
    }

    /// The place of each kind of list.
    pub(super) fn list_places(&self) -> &ListPlaces {
        &self.lists.places
    }

    /// Restores the places of the lists, and the list that the list panel shows, from the saved view. The evolution
    /// list lists the evolution of the commit of the entry that it was left on.
    pub(super) fn restore_list_places(&mut self, places: ListPlaces, shown_kind: ListKind) {
        if let Some(ItemKey::Evolution { change, .. }) = &places.evolution.item {
            self.lists.evolution = Some(change.clone());
        }

        self.lists.places = places;
        self.lists.shown_kind = shown_kind;
        // The places were left among the items of another time, so the next refresh finds their items by their keys.
        self.lists.carried = Default::default();
    }

    /// Makes `place` the place of the list of `kind`, which it opens at next.
    pub(super) fn set_list_place(&mut self, kind: ListKind, place: ListPlace) {
        *self.lists.places.get_mut(kind) = place;
    }

    /// The list that the list panel shows: the open list, or else the last list that was open, on the item that it was
    /// left on.
    pub(crate) fn panel_list(&self) -> PanelList<'_> {
        if let Some(list) = self.list() {
            return PanelList {
                kind: list.kind,
                items: list.items,
                head: (list.head < list.items.len()).then_some(list.head),
                selected: Some(list.selected_range()),
            };
        }

        let kind = self.lists.shown_kind;
        let items = self.list_items(kind);
        let head = self.lists.places.get(kind).index;

        PanelList {
            kind,
            items,
            head: (head < items.len()).then_some(head),
            selected: None,
        }
    }

    /// Selects the item at `index` of the list that the list panel shows, and opens the list if it is closed. The
    /// evolution list opens on the selected commit, so an index in the evolution of another commit selects nothing.
    pub(super) fn select_in_list_panel(&mut self, index: usize) {
        if self.list().is_none() {
            let evolution = self.lists.evolution.clone();
            self.act(Action::OpenList(self.lists.shown_kind));
            if self.list_panel_kind() == ListKind::Evolution && self.lists.evolution != evolution {
                return;
            }
        }

        self.change_list(|len, anchor, head| {
            if let Some(last) = len.checked_sub(1) {
                let index = index.min(last);
                (*anchor, *head) = (index, index);
            }
        });
    }

    /// Moves the open list's head to the item at `index`, and the anchor with it unless extend mode is open, as `j`
    /// and `k` do.
    pub(super) fn go_to_in_list(&mut self, index: usize) {
        let extending = self.modes.extending().is_some();
        self.change_list(|len, anchor, head| {
            if let Some(last) = len.checked_sub(1) {
                *head = index.min(last);

                if !extending {
                    *anchor = *head;
                }
            }
        });
    }

    /// The commit of `change`, if the stack has it.
    pub(crate) fn commit_model(&self, change: &ChangeId) -> Option<&CommitModel> {
        let index = *self.stack.as_ref()?.indices.get(change)?;

        self.stack_document.commits.get(index)
    }

    /// The entry of the description of the commit at `commit` of the stack, if the tree has it.
    pub(super) fn description_node(&self, commit: usize) -> Option<Node<'_, HunkId>> {
        (self.stack_document.tree.root().child(commit)?.children())
            .find(|node| matches!(node.key(), Key::Entry(EntryKey::Description(_))))
    }

    /// The node of `hunk` in the commit at `commit` of the stack, if the tree has it. The tree has the hunks of a file
    /// in the order of the file's diff, which it was built from.
    fn hunk_node(&self, commit: usize, hunk: &HunkRef) -> Option<Node<'_, HunkId>> {
        let (file, index) = self.hunk_indices(commit, hunk)?;
        let entry = self.stack_document.commits.get(commit)?.file_entry(file);

        self.stack_document
            .tree
            .root()
            .child(commit)?
            .child(entry)?
            .child(index?)
            .filter(|node| matches!(node.key(), Key::Hunk(key) if *key == hunk.hunk))
    }

    /// The revision of the items of the list of `kind`, which changes when they do.
    fn items_revision(&self, kind: ListKind) -> Option<Revision> {
        match kind {
            ListKind::Comments => Some(self.comments.order_revision()),
            ListKind::Unreviewed => Some(self.unreviewed.revision),
            ListKind::Search => self.search_revision(),
            ListKind::Evolution => self
                .lists
                .evolution
                .as_ref()
                .and_then(|change| self.evolutions.get(change))
                .map(|evolution| evolution.revision),
        }
    }

    /// Changes the cursor of the innermost open list with `change`, which gets the number of its items, its anchor and
    /// its head, and selects the head's item. The cursor keeps the keys of its items, so that it finds them again after
    /// they move. Returns what `change` returns, or `None` while no list is open.
    fn change_list<R>(&mut self, change: impl FnOnce(usize, &mut usize, &mut usize) -> R) -> Option<R> {
        let kind = self.list()?.kind;
        let len = self.list_items(kind).len();
        let (_, list) = self.modes.list_mut()?;
        let head = self.lists.places.get_mut(kind);
        let result = change(len, &mut list.anchor.index, &mut head.index);
        let (anchor, head) = (list.anchor.index, head.index);

        // A list without items keeps the keys of the items that it was left on.
        if len > 0 {
            let items = self.list_items(kind);
            let key = |index: usize| items.get(index).and_then(|item| self.item_key(&item));
            let (anchor, head) = (key(anchor), key(head));

            if let Some((_, list)) = self.modes.list_mut() {
                list.anchor.item = anchor;
            }

            self.lists.places.get_mut(kind).item = head;
        }

        self.select_list_head();

        Some(result)
    }

    /// The node of `target` in the commit at `commit` of the stack's tree, if the tree has it.
    fn target_node(&self, commit: usize, target: &ReviewTarget) -> Option<Node<'_, HunkId>> {
        match target {
            ReviewTarget::Description(_) => self.description_node(commit)?.child(0),
            ReviewTarget::Hunk(hunk) => self.hunk_node(commit, hunk),
        }
    }

    /// Whether `key` is the key of `item`, which [`item_key`](Self::item_key) gives, without building that key.
    fn has_key(&self, item: &ListItem, key: &ItemKey) -> bool {
        match (item, key) {
            (ListItem::Comment(id), ItemKey::Comment(other)) => id == other,
            (ListItem::Unreviewed { target, .. }, key) => target.has_key(key),
            (
                ListItem::Evolution { change, entry },
                ItemKey::Evolution {
                    change: other,
                    entry: other_entry,
                },
            ) => change == other && entry == other_entry,
            (ListItem::Match(_), _) => self.item_key(item).as_ref() == Some(key),
            _ => false,
        }
    }

    /// The index of the item of `items` with the key `key`. For the place of a match, it is the index of the first
    /// match at or after the place, or else of the last match. Returns `None` if no item has the key, and for a match
    /// while the search's document is gone, since the matches then lead nowhere.
    fn index_of(&self, items: ListItems<'_>, key: &ItemKey) -> Option<usize> {
        match (items, key) {
            (ListItems::Comments(ids), ItemKey::Comment(id)) => ids.iter().position(|other| other == id),
            (ListItems::Unreviewed(unreviewed), key) => unreviewed.index_of(key),
            (ListItems::Search(matches), ItemKey::Match(place)) => {
                self.search_document()?;

                self.match_at_or_after(matches, place)
                    .or_else(|| matches.len().checked_sub(1))
            }
            (ListItems::Search(matches), key) => matches.iter().position(|found| {
                let item = ListItem::Match(found.clone());

                self.has_key(self.searched_item(&item), key)
            }),
            (ListItems::Evolution { change, entries }, ItemKey::Evolution { change: other, entry }) => entries
                .filter(|_| change == Some(other))?
                .iter()
                .position(|candidate| candidate.id() == entry),
            _ => None,
        }
    }

    /// `place`, a place among the items of `items` before they changed to `items`: the index of its item, or else
    /// `fallback`, as far as `items` go. A list without items keeps its place for the items that may come back.
    fn carried(&self, items: ListItems<'_>, place: &ListPlace, fallback: usize) -> ListPlace {
        let Some(last) = items.len().checked_sub(1) else {
            return place.clone();
        };

        let index = place.item.as_ref().and_then(|key| self.index_of(items, key));

        ListPlace {
            item: place.item.clone(),
            index: index.unwrap_or(fallback).min(last),
        }
    }

    /// The index of the file of `hunk` in the commit at `commit` of the stack, and the index of the hunk in the file's
    /// diff, if it is known.
    fn hunk_indices(&self, commit: usize, hunk: &HunkRef) -> Option<(usize, Option<usize>)> {
        let files = self.stack_document.commits.get(commit)?.files();
        let file = files.binary_search_by(|file| file.path.cmp(&hunk.path)).ok()?;
        let index = files[file].diff.shape().and_then(|shape| shape.hunk_index(hunk.hunk));

        Some((file, index))
    }
}

/// The columns of the rows that the description and every hunk of a commit have in the unreviewed list, whether they
/// are reviewed or not.
struct CommitRows {
    change: ChangeId,

    /// The revision of the commit that the columns were measured for.
    revision: Revision,

    columns: Columns,

    /// The columns of the rows of the hunks of each file whose diff is known, by the versions of the diff that the
    /// file shows and the length of the prefix of the commit's change ID, which are what the rows show.
    files: HashMap<(DiffKey, usize), Columns>,
}

/// Moves the head at `head` of a list of `len` items, with the anchor at `anchor`, and returns what the movement did,
/// or `None` when it means nothing in a list. The next and the previous item go around the ends of the list, as `j` and
/// `k` do in the tree, unless `extending` or not `wraps`, which stop at the ends. The cursor extends while `extending`,
/// and otherwise shrinks to the head. A list without items keeps its cursor where it was left, for the items that may
/// come back, whatever the movement.
fn go(
    len: usize,
    anchor: &mut usize,
    head: &mut usize,
    movement: Movement,
    extending: bool,
    wraps: bool,
) -> Option<Moved> {
    let Some(last) = len.checked_sub(1) else {
        return Some(Moved::Unchanged);
    };

    let wraps = wraps && !extending;
    let (new_head, wrapped) = match movement {
        Movement::Next if *head == last && wraps => (0, true),
        Movement::Previous if *head == 0 && wraps => (last, true),
        Movement::Next => ((*head + 1).min(last), false),
        Movement::Previous => (head.saturating_sub(1), false),
        Movement::First => (0, false),
        Movement::Last => (last, false),
        Movement::Parent | Movement::Child | Movement::Position => return None,
    };
    let changed = new_head != *head;
    *head = new_head;

    if !extending {
        *anchor = new_head;
    }

    Some(match (wrapped, changed) {
        (true, _) => Moved::Wrapped,
        (false, true) => Moved::Changed,
        (false, false) => Moved::Unchanged,
    })
}

/// A comment's ID as its UUID's number, since the ID itself has no encoding.
mod comment_id {
    use review::CommentId;
    use serde::{Deserialize as _, Deserializer, Serializer, de::Error as _};
    use uuid::Uuid;

    pub(super) fn serialize<S: Serializer>(id: &CommentId, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u128(Uuid::from(*id).as_u128())
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<CommentId, D::Error> {
        let uuid = Uuid::from_u128(u128::deserialize(deserializer)?);

        CommentId::try_from(uuid).map_err(D::Error::custom)
    }
}
