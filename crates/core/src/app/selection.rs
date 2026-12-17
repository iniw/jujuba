//! The one selection that keys, [lists](super::lists), [search](super::search) and the [mouse](super::mouse) all move.
//! Every pane shows it at its own level (see [`super::panes`]).
//!
//! Moving is showing, so no separate step is needed to open an item. What the screen shows depends only on the current
//! state, never on how the user got there. Built on [`jujuba_outline::Selection`] (a position and a level), the selection has
//! a part for each pane of the tree, each within the part of the pane before it: a range of commits, which the stack
//! pane selects; the entries and folders that the files pane selects among the range's entries; and the hunks, lines
//! or tokens that the diff pane selects under those entries. Each pane shows all of what the part before it selects,
//! so the diff pane shows the selected entries one after another, and its `j` and `k` go from the last hunk of one
//! entry to the first of the next. The keys act on the part of one pane, the selection's [`Depth`], whose pane has the
//! focus. The parts below it stay, so that `l` and `L` go back to them, until a change of a part leaves a part below
//! it outside, which drops that part.
//!
//! A range of commits is always the commits between two ends, because jj can't diff a set of commits with gaps. The
//! parts inside the range are nodes of the range's document. That is the stack's document for one commit, the interdiff
//! of an evolution entry of the commit when the selection names one, or the combined document of the range for several
//! commits. The parts can't widen the range, because they belong to the one commit node of the range's document, which
//! bounds their movements. The selection names its document, which the [documents](super::documents) hold by its key.
//!
//! Following the review model of [`super`], the selection is a best-effort cursor over derived repository state. The
//! ends of a range are named by change ID, which gives the range its identity across rewrites, and hold their
//! indices in the stack, which give what it covers now. A new stack resolves the change IDs into indices again, in
//! [`App::set_stack`], with the rules that [`CommitRange::carry`] describes, so a commit that the agent inserts
//! between the ends joins the range.
//!
//! The panes show the selection as soon as it changes. While what they show of it isn't complete, the screen keeps the
//! panes of the last complete frame for a moment, as [`view::Hold`](crate::view::Hold) describes.

use std::{borrow::Cow, mem, ops::RangeInclusive};

use itertools::{Either, Itertools as _};
use jujuba_model::{ChangeId, HunkId, RepoPath};
use jujuba_outline::{
    EntryKey, Folder, Folds, Key, Level, LineKey, Moved, Movement, Node, Part, PartId, SelectionKeys, Step, Tree,
    Within,
};
use jujuba_repo::{EntryId, Parent};
use jujuba_review::ChangeRange;

use crate::{
    app::{
        App, Document, DocumentKey, EvolutionPlace, Loading, document::Window, documents::ListedDocument,
        stack::StackModel,
    },
    commits::{CombinedFile, DiffState, HunkCommits},
};

/// The nested chain of active scopes from the selected commits down to the focused level, including any listed
/// evolution version, as the statusline shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SelectionScope {
    /// The selected commit or range of commits.
    pub commits: Option<CommitsScope>,

    /// The evolution version of the single selected commit, when viewing an interdiff whose evolution has been listed.
    pub version: Option<EvolutionPlace>,

    /// The entries selected in the files pane, when the focus is in the files or diff pane.
    pub files: Option<EntriesScope>,

    /// The selection in the diff pane, when the focus is in the diff pane.
    pub diff: Option<DiffScope>,
}

/// The commit or range of commits selected in the stack pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommitsScope {
    One(CommitStep),

    /// A range of two or more commits, from `oldest` to `newest`.
    Range {
        oldest: CommitStep,
        newest: CommitStep,
        count: usize,
    },
}

/// Two or more entries, optionally including the commit's description.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntryCounts {
    pub has_description: bool,
    pub files: usize,
}

/// One or more entries selected in the files pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntriesScope {
    Description,
    File(RepoPath),

    /// A single folder selected in the files pane.
    Folder(RepoPath),

    Multiple(EntryCounts),
}

/// A single entry (a commit's description or one file).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryScope {
    Description,
    File(RepoPath),
}

/// What the diff pane selects within the files pane's entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffScope {
    /// A selection inside a single entry.
    Single {
        entry: EntryScope,

        /// The selected hunk(s), or `None` when the entry has no hunks yet (such as a pending or failed diff) and
        /// stands as one itself.
        hunks: Option<HunkRange>,

        /// The selected line(s), when focused at the line or token level.
        lines: Option<LineRange>,

        /// The selected token(s), when focused at the token level on tokenized lines.
        tokens: Option<TokenRange>,
    },

    /// A selection spanning multiple entries.
    CrossEntry {
        entries: EntryCounts,
        level: CrossEntryLevel,
        count: usize,
    },
}

/// The range of hunks selected within one entry (`first <= last`, 0-based indices of `count` total hunks).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HunkRange {
    pub first: usize,
    pub last: usize,
    pub count: usize,
}

/// The first and last lines selected, in document order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineRange {
    pub first: LineKey,
    pub last: LineKey,
}

/// The token(s) selected at the token level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenRange {
    /// Tokens on a single line (`first <= last`, 0-based indices).
    WithinLine { first: usize, last: usize },

    /// Tokens spanning multiple lines.
    AcrossLines { count: usize },
}

/// The focused level of a diff selection that spans multiple entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrossEntryLevel {
    Hunk,
    Line,
    Token,
}

/// A commit with its change ID and shortest unique prefix length.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitStep {
    pub id: ChangeId,
    pub prefix_len: usize,
}

/// The one selection.
#[derive(Clone, Debug, PartialEq)]
pub enum Selection {
    /// Nothing, while the stack has no commits.
    Empty,

    /// A range of commits, and the parts of the files and the diff pane inside it.
    Commits(CommitsSelection),
}

impl Selection {
    /// The selection of `commits` at their evolution entry `entry`, with the parts `inside` them and the keys in the
    /// pane of `depth`, or in the deepest pane before it that has a part. A range of several commits has no evolution
    /// entries, so it drops `entry`.
    pub fn new(commits: CommitRange, entry: Option<EntryId>, inside: Option<Inside>, depth: Depth) -> Self {
        let reach = match &inside {
            None => Depth::Stack,
            Some(Inside { diff: None, .. }) => Depth::Files,
            Some(_) => Depth::Diff,
        };

        Self::Commits(CommitsSelection {
            entry: entry.filter(|_| commits.is_one()),
            commits,
            inside: inside.map(Box::new),
            depth: depth.min(reach),
        })
    }

    /// The commit at `index` of `stack`, as a whole.
    pub fn commit(stack: &StackModel, index: usize) -> Self {
        Self::new(CommitRange::one(stack, index), None, None, Depth::Stack)
    }

    pub fn commits(&self) -> Option<&CommitRange> {
        match self {
            Self::Empty => None,
            Self::Commits(selected) => Some(&selected.commits),
        }
    }

    /// The evolution entry of the one selected commit that the panes show instead of the commit.
    pub fn entry(&self) -> Option<&EntryId> {
        match self {
            Self::Empty => None,
            Self::Commits(selected) => selected.entry.as_ref(),
        }
    }

    /// The selection of the same commit and parts inside it, at the evolution entry `entry` of the commit, or in the
    /// commit itself if `entry` is `None`. A range of several commits has no evolution entries.
    pub fn with_entry(&self, entry: Option<EntryId>) -> Self {
        match self {
            Self::Empty => Self::Empty,
            Self::Commits(selected) => Self::new(
                selected.commits.clone(),
                entry,
                selected.inside.as_deref().cloned(),
                selected.depth,
            ),
        }
    }

    pub fn inside(&self) -> Option<&Inside> {
        match self {
            Self::Empty => None,
            Self::Commits(selected) => selected.inside.as_deref(),
        }
    }

    /// The pane whose part the keys move.
    pub fn depth(&self) -> Depth {
        match self {
            Self::Empty => Depth::Stack,
            Self::Commits(selected) => selected.depth,
        }
    }

    /// The entries that the files pane selects, while the keys are in them or below, once they are found.
    pub fn entries(&self) -> Option<&jujuba_outline::Selection> {
        match (self.depth(), self.inside()?) {
            (Depth::Stack, _) => None,
            (Depth::Files | Depth::Diff, inside) => inside.files.found(),
        }
    }

    /// The nodes of the part that the keys move inside the range, the entries or the diff pane's nodes, once they
    /// are found. `None` while the keys move the commits.
    pub fn nodes(&self) -> Option<&jujuba_outline::Selection> {
        let inside = self.inside()?;

        match self.depth() {
            Depth::Stack => None,
            Depth::Files => inside.files.found(),
            Depth::Diff => inside.diff.as_ref()?.found(),
        }
    }

    /// The deepest part of the selection that is found: the diff pane's nodes, or else the files pane's entries, also
    /// while the keys move a part above it.
    pub fn deepest(&self) -> Option<&jujuba_outline::Selection> {
        let inside = self.inside()?;

        inside.diff.as_ref().and_then(Nodes::found).or(inside.files.found())
    }

    /// Whether a part of the selection waits for its document to find its nodes.
    pub fn is_awaiting(&self) -> bool {
        self.inside().is_some_and(|inside| {
            [Some(&inside.files), inside.diff.as_ref()]
                .into_iter()
                .flatten()
                .any(|nodes| matches!(nodes, Nodes::Awaiting(_)))
        })
    }

    /// The selection of `part`, a node or a folder below the commit node of the document of `commits`. The files pane's
    /// part is the entry or the folder that holds `part`, and the diff pane's part is `part` itself when it is below an
    /// entry. The keys move the part of the pane of `part`'s level.
    pub fn of_part(commits: &CommitRange, part: Part<'_, HunkId>) -> Selection {
        let diff = (part.level() > Level::Entry).then(|| Nodes::Found(jujuba_outline::Selection::part(part)));
        let depth = if diff.is_some() { Depth::Diff } else { Depth::Files };
        let inside = Inside {
            files: Nodes::Found(jujuba_outline::Selection::part(entry(part))),
            diff,
        };

        Self::new(commits.clone(), None, Some(inside), depth)
    }

    /// The selection of the same commits and evolution entry with `inside` inside them, and the keys in the pane of
    /// `depth`, as [`new`](Self::new) limits it.
    pub fn with_inside(&self, inside: Option<Inside>, depth: Depth) -> Self {
        match self {
            Self::Empty => Self::Empty,
            Self::Commits(selected) => Self::new(selected.commits.clone(), selected.entry.clone(), inside, depth),
        }
    }

    /// The head of the part that the keys move in `scope`, its document, which may be a folder, or the bound of the
    /// scope while the keys move the commits, or until the part is found.
    pub fn head_in<'a>(&self, scope: Scope<'a>) -> Part<'a, HunkId> {
        match self.nodes() {
            Some(nodes) if nodes.is_in(&scope.document.tree) => nodes.head_part(&scope.document.tree),
            _ => Part::Node(scope.bound),
        }
    }
}

/// A range of commits, and the parts of the files and the diff pane inside it, with the pane whose part the keys move.
///
/// Its fields are private, so that only [`Selection::new`] makes it, which keeps the keys in a pane that has a part,
/// and an evolution entry only on one commit.
#[derive(Clone, Debug, PartialEq)]
pub struct CommitsSelection {
    commits: CommitRange,

    /// The evolution entry of the one commit of the range that the panes show instead of the commit, whose interdiff
    /// holds the parts inside.
    entry: Option<EntryId>,

    /// The parts of the panes after the stack pane, once the keys went into the range.
    inside: Option<Box<Inside>>,

    /// The pane whose part the keys move.
    depth: Depth,
}

/// The pane of the tree whose part of the selection the keys move.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Depth {
    /// The stack pane, whose part is the range of commits.
    Stack,

    /// The files pane, whose part is the selected entries and folders.
    Files,

    /// The diff pane, whose part is the selected hunks, lines or tokens.
    Diff,
}

/// The commits between two ends, in the order of the stack, which is the order of the graph.
///
/// It has no constructor from a set of commits: it is made from two indices of a stack, and only
/// [`carry`](Self::carry) makes it again for a new stack. Its indices belong to the stack that made it, which its
/// accessors check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitRange {
    anchor: ChangeId,
    head: ChangeId,
    anchor_index: usize,
    head_index: usize,

    /// The generation of the stack that the indices belong to.
    stack: u64,
}

impl CommitRange {
    /// The commit at `index` of `stack` alone.
    ///
    /// # Panics
    ///
    /// If `stack` has no commit at `index`.
    pub fn one(stack: &StackModel, index: usize) -> Self {
        Self::between(stack, index, index)
    }

    /// The commits of `stack` between the indices `anchor` and `head`, both included.
    ///
    /// # Panics
    ///
    /// If `stack` has no commit at one of them.
    pub fn between(stack: &StackModel, anchor: usize, head: usize) -> Self {
        Self {
            anchor: stack.change(anchor).clone(),
            head: stack.change(head).clone(),
            anchor_index: anchor,
            head_index: head,
            stack: stack.generation,
        }
    }

    /// The commits of `stack` between the commits of the changes `anchor` and `head`, or `None` if the stack lacks one.
    pub fn find(stack: &StackModel, anchor: &ChangeId, head: &ChangeId) -> Option<Self> {
        Some(Self::between(stack, stack.index_of(anchor)?, stack.index_of(head)?))
    }

    /// The indices of the commits in `stack`, the stack that the range belongs to.
    pub fn indices(&self, stack: &StackModel) -> RangeInclusive<usize> {
        self.check(stack);

        self.anchor_index.min(self.head_index)..=self.anchor_index.max(self.head_index)
    }

    /// The index of the end that the movements move.
    pub fn head_index(&self, stack: &StackModel) -> usize {
        self.check(stack);

        self.head_index
    }

    pub fn anchor_index(&self, stack: &StackModel) -> usize {
        self.check(stack);

        self.anchor_index
    }

    /// Whether the range has the same ends as `other`, by their changes.
    pub fn has_ends_of(&self, other: &Self) -> bool {
        (&self.anchor, &self.head) == (&other.anchor, &other.head)
    }

    /// Whether the range is one commit, whose ends are the same.
    pub fn is_one(&self) -> bool {
        self.anchor_index == self.head_index
    }

    /// The change of the end that the movements move.
    pub fn head(&self) -> &ChangeId {
        &self.head
    }

    /// The changes of the anchor and the head of the range.
    pub fn ends(&self) -> (&ChangeId, &ChangeId) {
        (&self.anchor, &self.head)
    }

    /// The range in `new`, the stack that replaces `old`, or `None` when `new` has no commits.
    ///
    /// Implements the best-effort cursor rule of [`super`] for reloads (called from [`App::set_stack`]): the ends
    /// follow [`StackModel::carry_ends`]. A single commit that `new` doesn't have is replaced by the commit that took
    /// its place: its child, which jj rebased onto its parent, else its parent. A range none of whose commits `new`
    /// has is replaced in the same way, from its head.
    pub fn carry(&self, old: &StackModel, new: &StackModel) -> Option<Self> {
        let head = self.head_index(old);

        match old.carry_ends(new, self.anchor_index(old), head) {
            Some((anchor, head)) => Some(Self::between(new, anchor, head)),
            None => Some(Self::one(new, old.successor_in(new, head)?)),
        }
    }

    /// The range of comments that names the same commits: each commit of the range, newest first.
    pub fn to_change_range(&self, stack: &StackModel) -> ChangeRange {
        ChangeRange::new(
            self.indices(stack)
                .map(|index| stack.change(index).clone())
                .collect_vec(),
        )
        .expect("a commit range isn't empty")
    }

    fn check(&self, stack: &StackModel) {
        debug_assert_eq!(
            self.stack, stack.generation,
            "a commit range is only read with the stack that resolved it"
        );
    }
}

/// The parts of a selection inside its range of commits, in the range's document.
#[derive(Clone, Debug, PartialEq)]
pub struct Inside {
    /// The files pane's part: the entries and folders that it selects, under the range's commit node.
    pub files: Nodes,

    /// The diff pane's part: the hunks, lines or tokens that it selects under the entries, once the keys went into
    /// them. A file without hunks, such as one whose diff is pending, counts as one hunk.
    pub diff: Option<Nodes>,
}

/// A part of a selection inside its range.
#[derive(Clone, Debug, PartialEq)]
pub enum Nodes {
    /// The positions and nodes, in the current tree of the range's document.
    Found(jujuba_outline::Selection),

    /// The nodes by their keys, until the range's document can find them.
    Awaiting(Keys),
}

impl Nodes {
    pub fn found(&self) -> Option<&jujuba_outline::Selection> {
        match self {
            Self::Found(nodes) => Some(nodes),
            Self::Awaiting(_) => None,
        }
    }
}

/// The positions of a part of a selection by their keys.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Keys {
    /// Keys of the range's document, which it finds once it has listed its files.
    Document(SelectionKeys<HunkId>),

    /// The first entry of the range's document, which it finds once it has listed its files. A range of several
    /// commits has no description, so it has no entry before then.
    FirstEntry,
}

/// A selection by the keys of its nodes, which outlasts the stack, so that undo can go back to it. It names no
/// evolution entry, because no action that undo records is available while the panes show one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SavedSelection {
    Empty,
    Commits {
        anchor: ChangeId,
        head: ChangeId,

        /// The keys of the files pane's part, and of the diff pane's part under it.
        inside: Option<Box<(Keys, Option<Keys>)>>,

        depth: Depth,
    },
}

/// The document whose tree holds the nodes of a selection, and the node that bounds them there, the commit node of its
/// range.
#[derive(Clone, Copy)]
pub struct Scope<'a> {
    pub document: &'a Document,
    pub bound: Node<'a, HunkId>,

    /// The document with what a worker listed of it, unless it is the stack's document. Without its files, it has no
    /// rows below its description, and the keys of awaiting nodes can't be found in it.
    pub listed: Option<&'a ListedDocument>,
}

impl<'a> Scope<'a> {
    pub fn key(self) -> &'a DocumentKey {
        self.listed.map_or(&DocumentKey::Stack, |listed| &listed.key)
    }

    /// Whether a worker is listing the document's files.
    pub fn is_listing(self) -> bool {
        self.listed
            .is_some_and(|listed| matches!(listed.loading, Loading::Listing { .. }))
    }

    fn is_listed(self) -> bool {
        self.listed
            .is_none_or(|listed| matches!(listed.loading, Loading::Listed))
    }
}

impl App {
    /// The document whose tree holds the nodes of `selection`, and the node that bounds them, if the app holds the
    /// document that `selection` names.
    pub fn scope(&self, selection: &Selection) -> Option<Scope<'_>> {
        let indices = self.indices_of(selection)?;
        if indices.start() == indices.end() && selection.entry().is_none() {
            let document = &self.stack_document;
            return Some(Scope {
                document,
                bound: document.tree.root().child(*indices.start())?,
                listed: None,
            });
        }

        let listed = self
            .documents
            .listed()
            .iter()
            .find(|listed| self.names(selection, &listed.key))?;

        Some(Scope {
            document: &listed.document,
            bound: listed.document.tree.root().child(0)?,
            listed: Some(listed),
        })
    }

    /// The indices in the stack of the commits of `selection`'s range.
    pub fn indices_of(&self, selection: &Selection) -> Option<RangeInclusive<usize>> {
        Some(selection.commits()?.indices(self.stack.as_ref()?))
    }

    /// The tree, current or previous, of any document, that `nodes` were made in.
    pub fn tree_holding(&self, nodes: &jujuba_outline::Selection) -> Option<&Tree<HunkId>> {
        self.documents()
            .flat_map(Document::trees)
            .find(|tree| nodes.is_in(tree))
    }

    /// Finds the parts inside the selection in the current tree of its document, after the document rebuilt its tree,
    /// listed its files, or became the document of the selection, as when the selection goes to an evolution entry of
    /// its commit. Nodes that are gone from the tree fall to the nearest nodes that survive. Entries that no longer fit
    /// in their range leave the selection at the commits, and the diff pane's nodes that no longer fit in the entries
    /// leave it at the entries.
    pub fn resolve_insides(&mut self) {
        let selection = &self.selection;
        let Some(inside) = selection.inside() else {
            return;
        };
        let Some(scope) = self.scope(selection) else {
            return;
        };
        let tree = &scope.document.tree;
        let is_current = |nodes: &Nodes| matches!(nodes, Nodes::Found(nodes) if nodes.is_in(tree));
        if is_current(&inside.files) && inside.diff.as_ref().is_none_or(is_current) {
            return;
        }

        // Keys and cross-document selections wait for the files of a document that hasn't listed its entries yet, and
        // awaiting keys also wait for a tree that has the diffs that its files have.
        if (scope.is_listing() && !scope.document.has_entries())
            || ((!scope.is_listed() || scope.document.tree_is_stale) && selection.is_awaiting())
        {
            return;
        }

        let in_bound = |node: Node<'_, HunkId>| {
            node.level() > Level::Commit && node.path().any(|node| node.id() == scope.bound.id())
        };
        let entries = match self.find_nodes(&inside.files, scope) {
            Finding::Found(entries) => Some(entries),
            Finding::Later(_) => return,
            Finding::Gone => None,
        };

        let nodes = match inside.diff.as_ref().map(|nodes| self.find_nodes(nodes, scope)) {
            Some(Finding::Found(nodes)) => Some(Nodes::Found(nodes)),
            Some(Finding::Later(keys)) => Some(Nodes::Awaiting(keys)),
            Some(Finding::Gone) | None => None,
        };

        let entries = entries.filter(|entries| in_bound(entries.head(tree)) && in_bound(entries.anchor(tree)));
        let resolved = entries.map(|entries| Inside {
            diff: nodes.filter(|nodes| match nodes {
                Nodes::Found(nodes) => holds(&entries, nodes, tree),
                Nodes::Awaiting(_) => true,
            }),
            files: Nodes::Found(entries),
        });
        self.selection = selection.with_inside(resolved, selection.depth());
    }

    /// Turns the parts inside the selection that the trees of the documents of `keys` hold into their keys, before
    /// those documents go away, so that the document that the selection names finds them.
    pub fn detach_insides(&mut self, keys: &[DocumentKey]) {
        let trees = keys
            .iter()
            .filter_map(|key| self.documents.get(key))
            .flat_map(|listed| listed.document.trees())
            .collect_vec();
        let detach = |selection: &Selection| {
            let inside = selection.inside()?;
            let detach = |nodes: &Nodes| match nodes {
                Nodes::Found(found) => trees.iter().find(|tree| found.is_in(tree)).map_or_else(
                    || nodes.clone(),
                    |tree| Nodes::Awaiting(Keys::Document(found.keys(tree))),
                ),
                Nodes::Awaiting(_) => nodes.clone(),
            };
            let inside = Inside {
                files: detach(&inside.files),
                diff: inside.diff.as_ref().map(detach),
            };

            Some(selection.with_inside(Some(inside), selection.depth()))
        };

        if let Some(selection) = detach(&self.selection) {
            self.selection = selection;
        }
    }

    /// The node that the keys act on: the head of the selection's part that the keys move, in the document that the
    /// panes show, or the first entry of a folder.
    pub fn head_node(&self) -> Node<'_, HunkId> {
        self.head_part().node()
    }

    /// The head of the selection's part that the keys move, in the document that the panes show: a node, or a folder
    /// of the files pane.
    pub fn head_part(&self) -> Part<'_, HunkId> {
        match self.scope(self.selection()) {
            Some(scope) => self.selection().head_in(scope),
            None => Part::Node(self.stack_document.tree.root()),
        }
    }

    /// The nested chain of active scopes from the selected commits down to the focused level, including any listed
    /// evolution version, in O(1) time for single-span selections (and proportional to the spans or covered entries in
    /// lowered mixed-entry selections).
    pub fn selection_scope(&self) -> SelectionScope {
        let Some(range) = self.selection.commits() else {
            return SelectionScope::default();
        };

        let Some(stack) = &self.stack else {
            return SelectionScope::default();
        };

        let indices = range.indices(stack);
        let commit_step = |index: usize| CommitStep {
            id: stack.change(index).clone(),
            prefix_len: self
                .stack_document
                .commits
                .get(index)
                .map_or(0, |commit| commit.details.change_id_prefix_len),
        };

        let commits = if indices.start() == indices.end() {
            CommitsScope::One(commit_step(*indices.start()))
        } else {
            CommitsScope::Range {
                oldest: commit_step(*indices.end()),
                newest: commit_step(*indices.start()),
                count: indices.end() - indices.start() + 1,
            }
        };

        let version = self
            .shown_evolution_place()
            .filter(|place| !matches!(place, EvolutionPlace::Unlisted));

        let (files, diff) = match self.selection.depth() {
            Depth::Stack => (None, None),
            Depth::Files | Depth::Diff => self.inner_selection_scope(),
        };

        SelectionScope {
            commits: Some(commits),
            version,
            files,
            diff,
        }
    }

    /// The files and diff scopes inside the selected commits, once their document has found them.
    fn inner_selection_scope(&self) -> (Option<EntriesScope>, Option<DiffScope>) {
        let Some(scope) = self.scope(&self.selection) else {
            return (None, None);
        };

        let tree = &scope.document.tree;
        let Some(entries) = self.selection.entries().filter(|entries| entries.is_in(tree)) else {
            return (None, None);
        };

        let files = entries_scope(entries, tree);

        if self.selection.depth() != Depth::Diff {
            return (files, None);
        }

        let Some(nodes) = self.selection.nodes().filter(|nodes| nodes.is_in(tree)) else {
            return (files, None);
        };

        (files, diff_scope(nodes, tree))
    }

    /// The position of the selection, which every pane keeps in view: the head of its deepest found part, in the
    /// document that the panes show, also while the keys move a part above it. So once the keys went into the entries,
    /// the files pane keeps in view the entry of the diff that the user reads, also while the stack pane has the focus.
    pub fn position(&self) -> Part<'_, HunkId> {
        let Some(scope) = self.scope(&self.selection) else {
            return Part::Node(self.stack_document.tree.root());
        };
        let tree = &scope.document.tree;

        match self.selection.deepest().filter(|nodes| nodes.is_in(tree)) {
            Some(nodes) => nodes.head_part(tree),
            None => Part::Node(scope.bound),
        }
    }

    /// The indices in the stack of the commits whose rows hold the position, newest first, which the stack pane
    /// highlights while the position is below the commits. In the document of one commit, it is that commit. In the
    /// document of a range of several commits, it is the commits that change a file or a file under a directory's
    /// folder, and the commits that changed the lines of a hunk, once a worker traced them, or else those that change
    /// its file. It takes time in proportion to the number of commits of the range.
    pub fn position_commits(&self) -> Vec<usize> {
        let position = self.position();
        let Some(indices) = self.indices_of(&self.selection) else {
            return Vec::new();
        };

        let model = position
            .node()
            .ancestor(Level::Commit)
            .and_then(|commit| self.document().commits.get(commit.index_in_parent()));
        let Some(model) = model.filter(|_| position.level() > Level::Commit) else {
            return Vec::new();
        };
        let Some(combined_files) = model.combined_files() else {
            return vec![*indices.start()];
        };

        match position {
            Part::Folder(folder) => {
                let directory = folder.key();

                indices
                    .filter(|&index| {
                        // The files under a directory follow the directory in the order of paths.
                        let files = self.stack_document.commits[index].files();
                        let under = files.partition_point(|file| file.path <= *directory);

                        files.get(under).is_some_and(|file| file.path.is_under(directory))
                    })
                    .collect()
            }
            Part::Node(node) => {
                let Some(CombinedFile {
                    commit_files,
                    hunk_commits,
                    ..
                }) = node
                    .ancestor(Level::Entry)
                    .and_then(|entry| combined_files.get(entry.index_in_parent()))
                else {
                    return Vec::new();
                };
                let traced = match (hunk_commits, node.ancestor(Level::Hunk)) {
                    (HunkCommits::Traced(hunks), Some(hunk)) => hunks.get(hunk.index_in_parent()),
                    _ => None,
                };
                let changed = match traced {
                    Some(traced) => Either::Left(traced.iter().map(|&file| &commit_files[file])),
                    None => Either::Right(commit_files.iter()),
                };

                if !matches!(self.document_loading(), Some(Loading::Listed)) {
                    return Vec::new();
                }

                changed.map(|file| indices.start() + file.commit).collect()
            }
        }
    }

    /// The entry that holds the position while the position is below the entries, whose row the files pane highlights
    /// with the rows of the folders that hold it.
    pub fn position_entry(&self) -> Option<Node<'_, HunkId>> {
        let position = self.position();

        position
            .node()
            .ancestor(Level::Entry)
            .filter(|_| position.level() > Level::Entry)
    }

    /// The entries that the panes show selected, in the document that the panes show: the files pane's part of the
    /// selection while the keys move it or the nodes under it, or `None` while the keys move the commits, when
    /// the panes show every entry of the range. The parts below the keys' depth, which the selection keeps for `l` and
    /// `L`, decide where the panes scroll but never what they show, so the diff pane's header and rows both read this.
    pub fn selected_entries(&self) -> Option<&jujuba_outline::Selection> {
        let tree = &self.document().tree;

        self.selection.entries().filter(|entries| entries.is_in(tree))
    }

    /// The nodes of the selection's part that the keys move, with the tree of the document that the panes show, which
    /// holds them.
    pub fn selected_nodes(&self) -> Option<(&jujuba_outline::Selection, &Tree<HunkId>)> {
        let tree = &self.document().tree;

        Some((self.selection.nodes().filter(|nodes| nodes.is_in(tree))?, tree))
    }

    /// Whether `node`, a node of the document that the panes show, is selected or under a selected node of the
    /// selection's part that the keys move, as the diff pane shows it.
    pub fn is_selected(&self, node: Node<'_, HunkId>) -> bool {
        match self.selection.depth() {
            Depth::Stack => self.is_in_range(node),
            Depth::Files | Depth::Diff => self.selection.nodes().is_some_and(|nodes| nodes.covers(node)),
        }
    }

    /// Whether `node`, a node of the document that the panes show, is an entry that the files pane's part of the
    /// selection selects or reaches into, or is in its range while the keys move the commits.
    pub fn holds_selected(&self, node: Node<'_, HunkId>) -> bool {
        match self.selection.depth() {
            Depth::Stack => self.is_in_range(node),
            Depth::Files | Depth::Diff => self.selection.entries().is_some_and(|entries| entries.meets(node)),
        }
    }

    /// Whether `folder`, a folder of the document that the panes show, is selected by the files pane's part of the
    /// selection, as [`jujuba_outline::Selection::selects_folder`] says, or is in its range while the keys move the commits.
    pub fn is_folder_selected(&self, folder: Folder<'_, HunkId>) -> bool {
        match self.selection.depth() {
            Depth::Stack => self.is_in_range(folder.first()),
            Depth::Files | Depth::Diff => self
                .selection
                .entries()
                .is_some_and(|entries| entries.selects_folder(folder)),
        }
    }

    /// Whether the panes show the commit at `index` of the stack as selected.
    pub fn is_commit_selected(&self, index: usize) -> bool {
        match (self.selection.commits(), &self.stack) {
            (Some(commits), Some(stack)) => commits.indices(stack).contains(&index),
            _ => false,
        }
    }

    /// The index in the stack of the commit that the keys act on: the head of the selected range.
    pub fn head_commit(&self) -> Option<usize> {
        Some(self.selection.commits()?.head_index(self.stack.as_ref()?))
    }

    /// The rows that the diff pane shows of `scope`'s document for `selection`: those of the entries that the files
    /// pane selects, or those of the whole range while the keys move the commits.
    pub fn window(&self, selection: &Selection, scope: Scope<'_>) -> Window {
        let document = scope.document;

        match selection.entries().filter(|entries| entries.is_in(&document.tree)) {
            Some(entries) => document.window_of_entries(entries),
            None => document.window_of(scope.bound),
        }
    }

    /// What the pane of the keys shows, which its movements stay within: every commit in the stack pane, the entries of
    /// the selection's commit or range in the files pane, and the entries that the files pane selects in the diff pane.
    pub fn pane_within(&self) -> Option<Within<'_, '_, HunkId>> {
        match self.selection.depth() {
            Depth::Stack => Some(Within::Node(self.stack_document.tree.root())),
            Depth::Files => Some(Within::Node(self.scope(&self.selection)?.bound)),
            Depth::Diff => {
                let tree = &self.scope(&self.selection)?.document.tree;
                let entries = self.selection.entries().filter(|entries| entries.is_in(tree))?;

                Some(Within::Entries { tree, entries })
            }
        }
    }

    /// Moves the part of the selection that the keys move by `movement`, extending it if `extending`, and returns what
    /// the movement did. `h` at the top of a pane's part and `l` from the stack or the files pane move the keys to the
    /// pane before or after it, and `L` to the deepest part, at the level of its position. So `h` and `l` move between
    /// the panes as they move between the levels inside the diff pane.
    pub fn go(&mut self, movement: Movement, extending: bool) -> Moved {
        let depth = self.selection.depth();
        let at_top = |selection: &Selection| selection.nodes().is_some_and(|nodes| nodes.level() <= Level::Hunk);

        match (depth, movement) {
            (Depth::Stack, Movement::Parent) => Moved::Unchanged,
            (Depth::Files, Movement::Parent) => self.leave(),
            (Depth::Diff, Movement::Parent) if at_top(&self.selection) => self.leave(),
            (Depth::Stack | Depth::Files, Movement::Child) => self.enter(),
            (Depth::Stack | Depth::Files, Movement::Position) => {
                // The keys go as deep as the parts reach.
                let entered = self.go_to_depth(Depth::Diff);

                match self.move_part(|nodes, within, folds| nodes.go(within, folds, movement, false)) {
                    Some(Moved::Changed) => Moved::Changed,
                    _ => entered,
                }
            }
            _ => self
                .move_part(|nodes, within, folds| nodes.go(within, folds, movement, extending))
                .unwrap_or(Moved::Unchanged),
        }
    }

    /// Moves the keys to the pane of `depth`, as far as the selection's parts reach, and returns whether they moved.
    pub fn go_to_depth(&mut self, depth: Depth) -> Moved {
        let moved = self.selection.with_inside(self.selection.inside().cloned(), depth);
        if moved.depth() == self.selection.depth() {
            return Moved::Unchanged;
        }

        self.selection = moved;

        Moved::Changed
    }

    /// Selects every node at the level of the part that the keys move within its parent: every commit in the stack
    /// pane, every row of the files pane, or every hunk of the entries in the diff pane, or the siblings of its
    /// head below them.
    pub fn select_level(&mut self) {
        self.move_part(|nodes, within, folds| nodes.select_level(within, folds));
    }

    /// The part of the selection that the keys move, as nodes of the stack's document: the commits of a range from its
    /// anchor to its head, or the entries or nodes inside one commit. `None` while the nodes aren't found yet, or when
    /// they are nodes of another document.
    pub fn selected_in_stack(&self) -> Option<jujuba_outline::Selection> {
        match self.selection.depth() {
            Depth::Stack => self.commits_in_stack(self.selection.commits()?),
            Depth::Files | Depth::Diff => {
                let tree = &self.stack_document.tree;

                self.selection.nodes().filter(|nodes| nodes.is_in(tree)).cloned()
            }
        }
    }

    /// Selects `part`, a node of the stack's document, or a node or a folder of the document that the panes show, as a
    /// click does: a commit of the stack pane, an entry or a folder in the files pane, or a node in the diff pane,
    /// within the entries that the files pane selects, or within all of them while the keys move the commits. Returns
    /// whether the selection changed.
    pub fn select_part(&mut self, part: PartId) -> bool {
        let Some(stack) = &self.stack else {
            return false;
        };
        let selection = if let Some(Part::Node(node)) = self.stack_document.tree.part(part)
            && node.level() == Level::Commit
        {
            Selection::commit(stack, node.index_in_parent())
        } else {
            let Some(scope) = self.scope(&self.selection) else {
                return false;
            };
            let tree = &scope.document.tree;
            let Some(part) = tree.part(part) else {
                return false;
            };

            let kept_nodes = self.selection.inside().and_then(|inside| inside.diff.as_ref()?.found());
            let (inside, depth) = match part.level() {
                Level::Root | Level::Commit => (None, Depth::Stack),
                Level::Entry => {
                    let entries = jujuba_outline::Selection::part(part);
                    let nodes = kept_nodes.filter(|nodes| nodes.is_in(tree) && holds(&entries, nodes, tree));
                    let inside = Inside {
                        files: Nodes::Found(entries),
                        diff: nodes.cloned().map(Nodes::Found),
                    };

                    (Some(inside), Depth::Files)
                }
                Level::Hunk | Level::Line | Level::Token => {
                    let folds = &self.view_options.folds;
                    let entries = match self.selection.entries() {
                        Some(entries) if entries.is_in(tree) => Some(entries.clone()),
                        _ => folds
                            .first_row(scope.bound)
                            .zip(folds.last_row(scope.bound))
                            .map(|(first, last)| jujuba_outline::Selection::parts(first, last)),
                    };
                    let Some(entries) = entries else {
                        return false;
                    };
                    let inside = Inside {
                        files: Nodes::Found(entries),
                        diff: Some(Nodes::Found(jujuba_outline::Selection::part(part))),
                    };

                    (Some(inside), Depth::Diff)
                }
            };
            self.selection.with_inside(inside, depth)
        };
        mem::replace(&mut self.selection, selection) != self.selection
    }

    /// Moves the head of the part of the selection that the keys move to `part`, a node or a folder of the document
    /// that the panes show, and unless `extending`, the anchor with it, as a drag in the diff pane does. The selection
    /// keeps its level. Returns whether it changed.
    pub fn go_to_part(&mut self, part: PartId, extending: bool) -> bool {
        self.move_part(|nodes, within, _| {
            within
                .tree()
                .part(part)
                .is_some_and(|target| nodes.go_to(within, target, extending))
        })
        .unwrap_or(false)
    }

    /// The selection of `part`, a node or a folder of the stack's document: its commit, and inside it the entry or the
    /// folder that holds the part and the part itself, with the keys in the pane of the part's level, or the commit
    /// alone for a commit node.
    pub fn stack_part_selection(&self, part: Part<'_, HunkId>) -> Selection {
        let stack = self.stack.as_ref().expect("a node of the stack's document has a stack");
        let Some(commit) = part.node().ancestor(Level::Commit) else {
            return Selection::Empty;
        };
        let commits = CommitRange::one(stack, commit.index_in_parent());

        match part.level() {
            Level::Commit => Selection::new(commits, None, None, Depth::Stack),
            _ => Selection::of_part(&commits, part),
        }
    }

    /// `selection` with the entries that the files pane selects now, if it is in the same range and they hold its
    /// nodes, so that the diff pane goes on showing them, as `j` keeps them.
    pub fn keeping_entries(&self, selection: Selection) -> Selection {
        let (Some(commits), Some(inside), Some(entries)) =
            (selection.commits(), selection.inside(), self.selection.entries())
        else {
            return selection;
        };
        let keeps = self.selection.commits() == Some(commits)
            && inside
                .diff
                .as_ref()
                .and_then(Nodes::found)
                .zip(self.tree_holding(entries))
                .is_some_and(|(nodes, tree)| holds(entries, nodes, tree));
        if !keeps {
            return selection;
        }

        let inside = Inside {
            files: Nodes::Found(entries.clone()),
            diff: inside.diff.clone(),
        };

        selection.with_inside(Some(inside), selection.depth())
    }

    /// The selection by the keys of its nodes.
    pub fn saved(&self, selection: &Selection) -> SavedSelection {
        let Selection::Commits(CommitsSelection {
            commits, inside, depth, ..
        }) = selection
        else {
            return SavedSelection::Empty;
        };

        let keys = |nodes: &Nodes| match nodes {
            Nodes::Found(nodes) => self.tree_holding(nodes).map(|tree| Keys::Document(nodes.keys(tree))),
            Nodes::Awaiting(keys) => Some(keys.clone()),
        };
        let inside = inside.as_ref().and_then(|inside| {
            let entries = keys(&inside.files)?;

            Some(Box::new((entries, inside.diff.as_ref().and_then(keys))))
        });

        let (anchor, head) = commits.ends();

        SavedSelection::Commits {
            anchor: anchor.clone(),
            head: head.clone(),
            inside,
            depth: *depth,
        }
    }

    /// The selection that `saved` names in the current stack: its ends, or else the newest commit if the stack lacks
    /// one of them, and then its parts inside, once its document can find them.
    pub fn restored(&self, saved: &SavedSelection) -> Selection {
        let Some(stack) = self.stack.as_ref().filter(|stack| !stack.stack.commits().is_empty()) else {
            return Selection::Empty;
        };
        let SavedSelection::Commits {
            anchor,
            head,
            inside,
            depth,
        } = saved
        else {
            return Selection::commit(stack, 0);
        };
        let Some(commits) = CommitRange::find(stack, anchor, head) else {
            return Selection::commit(stack, 0);
        };

        let inside = inside.as_deref().cloned().map(|(entries, nodes)| Inside {
            files: Nodes::Awaiting(entries),
            diff: nodes.map(Nodes::Awaiting),
        });

        Selection::new(commits, None, inside, *depth)
    }

    /// The nodes of `nodes` in the tree of `scope`'s document: carried from the tree that they were made in, or found
    /// by their keys.
    ///
    /// A file whose diff is pending has no hunks yet, so nodes below it, which the tree doesn't have, would fall to the
    /// nearest hunk of another entry, such as the description. They wait for the diff as their keys instead.
    fn find_nodes(&self, nodes: &Nodes, scope: Scope<'_>) -> Finding {
        let tree = &scope.document.tree;
        let (found, keys) = match nodes {
            Nodes::Found(nodes) if nodes.is_in(tree) => return Finding::Found(nodes.clone()),
            Nodes::Found(nodes) => {
                let Some(old) = self.tree_holding(nodes) else {
                    return Finding::Gone;
                };
                let (found, restored) = nodes.carry(old, tree);
                if restored.anchor_found && restored.head_found {
                    return Finding::Found(found);
                }

                (found, Cow::Owned(nodes.keys(old)))
            }
            Nodes::Awaiting(Keys::Document(keys)) => {
                let (found, restored) = jujuba_outline::Selection::restore(tree, keys);
                if restored.anchor_found && restored.head_found {
                    return Finding::Found(found);
                }

                (found, Cow::Borrowed(keys))
            }
            Nodes::Awaiting(Keys::FirstEntry) => {
                return jujuba_outline::Selection::first_in(Within::Node(scope.bound))
                    .map_or(Finding::Gone, Finding::Found);
            }
        };

        let names_pending_file = |path: &[Step<HunkId>]| {
            let Some(entry) = path.iter().position(|step| step.key.level() == Level::Entry) else {
                return false;
            };
            entry + 1 < path.len()
                && scope
                    .document
                    .file_of(tree.find(&path[..=entry]))
                    .is_some_and(|(_, file)| matches!(file.diff, DiffState::Pending))
        };
        if names_pending_file(&keys.anchor) || names_pending_file(&keys.head) {
            return Finding::Later(Keys::Document(keys.into_owned()));
        }

        Finding::Found(found)
    }

    /// Whether `node`, a node of the document that the panes show, is under the commit node of the selected range.
    fn is_in_range(&self, node: Node<'_, HunkId>) -> bool {
        self.scope(&self.selection)
            .is_some_and(|scope| node.path().any(|node| node.id() == scope.bound.id()))
    }

    /// Moves the keys to the pane before the one that they move, as `h` does. The part of the pane that they leave
    /// stays for `l` and `L`, unless it is the first node that [`enter`](Self::enter) selects anyway, so that `l` then
    /// `h` leaves the selection as it was, as `h` does inside the diff pane.
    fn leave(&mut self) -> Moved {
        let Some(scope) = self.scope(&self.selection) else {
            return Moved::Unchanged;
        };
        let tree = &scope.document.tree;
        let (depth, inside) = match (self.selection.depth(), self.selection.inside()) {
            (Depth::Stack, _) | (Depth::Diff, None) => return Moved::Unchanged,
            (Depth::Files, inside) => {
                let is_first = |inside: &&Inside| match inside {
                    Inside {
                        files: Nodes::Found(entries),
                        diff: None,
                    } => jujuba_outline::Selection::first_in(Within::Node(scope.bound)).as_ref() == Some(entries),
                    _ => false,
                };

                (Depth::Stack, inside.filter(|inside| !is_first(inside)).cloned())
            }
            (Depth::Diff, Some(inside)) => {
                let diff = match inside {
                    Inside {
                        files: Nodes::Found(entries),
                        diff: Some(Nodes::Found(nodes)),
                    } if entries.is_in(tree)
                        && jujuba_outline::Selection::first_in(Within::Entries { tree, entries }).as_ref()
                            == Some(nodes) =>
                    {
                        None
                    }
                    _ => inside.diff.clone(),
                };
                let inside = Inside {
                    files: inside.files.clone(),
                    diff,
                };

                (Depth::Files, Some(inside))
            }
        };
        self.selection = self.selection.with_inside(inside, depth);

        Moved::Changed
    }

    /// Moves the keys to the pane after the one that they move: to its part, or to the first node at the top of the
    /// part before it, which in the files pane is the first entry, and in the diff pane the first hunk of the
    /// entries.
    fn enter(&mut self) -> Moved {
        let depth = self.selection.depth();
        let Some(scope) = self.scope(&self.selection) else {
            return Moved::Unchanged;
        };
        let tree = &scope.document.tree;
        let inside = match (depth, self.selection.inside()) {
            (Depth::Stack, Some(inside)) => Some(inside.clone()),
            (Depth::Stack, None) => match jujuba_outline::Selection::first_in(Within::Node(scope.bound)) {
                Some(entries) => Some(Inside {
                    files: Nodes::Found(entries),
                    diff: None,
                }),
                // The keys after this one wait for the files too, as they do in the files pane.
                None if scope.is_listing() => Some(Inside {
                    files: Nodes::Awaiting(Keys::FirstEntry),
                    diff: None,
                }),
                None => None,
            },
            (Depth::Files, Some(inside @ Inside { diff: Some(_), .. })) => Some(inside.clone()),
            (
                Depth::Files,
                Some(Inside {
                    files: Nodes::Found(entries),
                    diff: None,
                }),
            ) if entries.is_in(tree) => {
                jujuba_outline::Selection::first_in(Within::Entries { tree, entries }).map(|nodes| Inside {
                    files: Nodes::Found(entries.clone()),
                    diff: Some(Nodes::Found(nodes)),
                })
            }
            _ => None,
        };
        let Some(inside) = inside else {
            return Moved::Unchanged;
        };

        let depth = match depth {
            Depth::Stack => Depth::Files,
            Depth::Files | Depth::Diff => Depth::Diff,
        };
        self.selection = self.selection.with_inside(Some(inside), depth);

        Moved::Changed
    }

    /// Moves the part of the selection that the keys move with `movement`, and returns what `movement` returns, or
    /// `None` while that part isn't found yet. The commits move as the commit nodes of the stack's document within its
    /// root, and drop the parts inside them unless they stay the same, and the evolution entry as far as
    /// [`carrying_entry`](Self::carrying_entry) doesn't carry it. The files pane's entries move within the range's
    /// commit node, and keep the diff pane's nodes while those stay under them. The diff pane's nodes move within the
    /// entries. `movement` also gets the folds of the files pane, whose rows the movements go through at the entry
    /// level.
    fn move_part<R>(
        &mut self,
        movement: impl FnOnce(&mut jujuba_outline::Selection, Within<'_, '_, HunkId>, &Folds) -> R,
    ) -> Option<R> {
        let Selection::Commits(CommitsSelection {
            commits,
            entry,
            inside,
            depth,
        }) = &self.selection
        else {
            return None;
        };

        let depth = *depth;
        let folds = &self.view_options.folds;

        let (selection, result) = match (depth, inside.as_deref()) {
            (Depth::Stack, _) => {
                let stack = self.stack.as_ref()?;
                let tree = &self.stack_document.tree;
                let mut nodes = self.commits_in_stack(commits)?;
                let result = movement(&mut nodes, self.pane_within()?, folds);
                let moved = CommitRange::between(
                    stack,
                    nodes.anchor(tree).index_in_parent(),
                    nodes.head(tree).index_in_parent(),
                );
                let stays = moved == *commits;

                (
                    Selection::new(
                        moved,
                        entry.clone().filter(|_| stays),
                        inside.as_deref().cloned().filter(|_| stays),
                        depth,
                    ),
                    result,
                )
            }
            (
                Depth::Files | Depth::Diff,
                Some(Inside {
                    files: Nodes::Found(entries),
                    diff: nodes,
                }),
            ) => {
                let scope = self.scope(&self.selection)?;
                let tree = &scope.document.tree;
                if !entries.is_in(tree) {
                    return None;
                }

                let mut entries = entries.clone();
                let (nodes, result) = match (depth, nodes) {
                    (Depth::Diff, Some(Nodes::Found(nodes))) if nodes.is_in(tree) => {
                        let mut nodes = nodes.clone();
                        let result = movement(&mut nodes, self.pane_within()?, folds);

                        (Some(nodes), result)
                    }
                    (Depth::Diff, _) => return None,
                    (_, nodes) => {
                        let result = movement(&mut entries, self.pane_within()?, folds);
                        let nodes = nodes
                            .as_ref()
                            .and_then(Nodes::found)
                            .filter(|nodes| holds(&entries, nodes, tree));

                        (nodes.cloned(), result)
                    }
                };
                let inside = Inside {
                    files: Nodes::Found(entries),
                    diff: nodes.map(Nodes::Found),
                };

                (self.selection.with_inside(Some(inside), depth), result)
            }
            (Depth::Files | Depth::Diff, _) => return None,
        };
        self.selection = self.carrying_entry(selection);

        Some(result)
    }

    /// The commits of `commits` as nodes of the stack's document, from its anchor to its head.
    fn commits_in_stack(&self, commits: &CommitRange) -> Option<jujuba_outline::Selection> {
        let stack = self.stack.as_ref()?;
        let commit = |index: usize| self.stack_document.tree.root().child(index);

        Some(jujuba_outline::Selection::between(
            commit(commits.anchor_index(stack))?,
            commit(commits.head_index(stack))?,
        ))
    }

    fn documents(&self) -> impl Iterator<Item = &Document> {
        [&self.stack_document]
            .into_iter()
            .chain(self.documents.listed().iter().map(|listed| &listed.document))
    }
}

/// What [`App::find_nodes`] found of a part of a selection.
enum Finding {
    /// The nodes, in the current tree of the part's document.
    Found(jujuba_outline::Selection),

    /// Nothing yet: the nodes are below a file whose diff the document doesn't have yet, so they wait as these keys.
    Later(Keys),

    /// Nothing: the nodes are gone.
    Gone,
}

impl StackModel {
    /// The indices in `new` of the ends of the range of this stack between the indices `a` and `b`, in the same
    /// order, for the stack `new` that replaces this one, or `None` when `new` has none of the range's commits.
    ///
    /// An end that `new` has, also rewritten or moved, stays on its commit, as [`index_in`](Self::index_in) finds
    /// it. An end that `new` doesn't have, because the agent abandoned it or rebased it out of the range, steps inward
    /// to the nearest commit of the old range that `new` has, so the range only ever shrinks toward what the user
    /// chose. The selection's range and the range of the
    /// search follow this rule, through [`CommitRange::carry`].
    fn carry_ends(&self, new: &StackModel, a: usize, b: usize) -> Option<(usize, usize)> {
        let survivor = |index: usize| self.index_in(new, index);
        let inward = |from: usize, to: usize| -> Option<usize> {
            if from <= to {
                (from..=to).find_map(survivor)
            } else {
                (to..=from).rev().find_map(survivor)
            }
        };

        Some((inward(a, b)?, inward(b, a)?))
    }

    /// The index in `new` of the commit that took the place of the commit at `index` of this stack, which `new`
    /// doesn't have: its nearest child, which jj rebased onto its parent when it was abandoned, else its parent, else
    /// the nearest commit that `new` has, or `None` when `new` has no commits.
    fn successor_in(&self, new: &StackModel, index: usize) -> Option<usize> {
        let commits = self.stack.commits();
        let survivor = |index: usize| self.index_in(new, index);
        let children = (0..index)
            .rev()
            .filter(|&child| commits[child].parents.contains(&Parent::Stack(index)));
        let parents = commits[index].parents.iter().filter_map(|parent| match parent {
            Parent::Stack(parent) => Some(*parent),
            Parent::Base(_) | Parent::Elided => None,
        });
        let nearest = (1..commits.len()).flat_map(|distance| [index.checked_sub(distance), Some(index + distance)]);

        children
            .chain(parents)
            .chain(nearest.flatten().filter(|&index| index < commits.len()))
            .find_map(survivor)
            .or_else(|| (!new.stack.commits().is_empty()).then_some(0))
    }
}

/// The entry of `part`, a node below a commit, or the folder that it is.
fn entry(part: Part<'_, HunkId>) -> Part<'_, HunkId> {
    match part {
        Part::Folder(_) => part,
        Part::Node(node) => Part::Node(
            node.ancestor(Level::Entry)
                .expect("a node below a commit is in an entry"),
        ),
    }
}

/// Whether `nodes`, the diff pane's nodes, are under `entries`, the files pane's, both of `tree`: whether their ends
/// are.
fn holds(entries: &jujuba_outline::Selection, nodes: &jujuba_outline::Selection, tree: &Tree<HunkId>) -> bool {
    entries.is_in(tree) && nodes.is_in(tree) && entries.covers(nodes.anchor(tree)) && entries.covers(nodes.head(tree))
}

/// The entries covered by the files-pane `selection` in `tree`, as an [`EntriesScope`], in time proportional to the
/// number of runs.
fn entries_scope(selection: &jujuba_outline::Selection, tree: &Tree<HunkId>) -> Option<EntriesScope> {
    if let (Part::Folder(anchor), Part::Folder(head)) = (selection.anchor_part(tree), selection.head_part(tree))
        && anchor == head
    {
        return Some(EntriesScope::Folder(head.key().clone()));
    }

    let mut total = 0usize;
    let mut has_description = false;
    let mut first_entry = None;

    for [first, last] in selection.runs_at(tree, Level::Entry) {
        if first_entry.is_none() {
            first_entry = Some(first);
        }

        // A commit's description is always its first entry, so it can only appear at the start of a run.
        if matches!(first.key(), Key::Entry(EntryKey::Description(_))) {
            has_description = true;
        }

        total += last.index_in_parent() - first.index_in_parent() + 1;
    }

    let first = first_entry?;

    if total == 1 {
        return match first.key() {
            Key::Entry(EntryKey::Description(_)) => Some(EntriesScope::Description),
            Key::Entry(EntryKey::File(path)) => Some(EntriesScope::File(path.clone())),
            _ => None,
        };
    }

    Some(EntriesScope::Multiple(EntryCounts {
        has_description,
        files: total - usize::from(has_description),
    }))
}

/// The diff-pane scope of `nodes` in `tree`.
fn diff_scope(nodes: &jujuba_outline::Selection, tree: &Tree<HunkId>) -> Option<DiffScope> {
    let (first, last) = nodes.ends(tree);

    // Resolve each end's line once first so token-level endpoints don't repeat the line binary search for hunk/entry,
    // and skip the second lookup when both ends are the same node.
    let first_line = first.ancestor(Level::Line);
    let first_up = first_line.unwrap_or(first);
    let first_hunk = first_up.ancestor(Level::Hunk);
    let first_entry = first_hunk.unwrap_or(first_up).ancestor(Level::Entry)?;

    let (last_line, last_hunk, last_entry) = if first.id() == last.id() {
        (first_line, first_hunk, first_entry)
    } else {
        let last_line = last.ancestor(Level::Line);
        let last_up = last_line.unwrap_or(last);
        let last_hunk = last_up.ancestor(Level::Hunk);
        let last_entry = last_hunk.unwrap_or(last_up).ancestor(Level::Entry)?;

        (last_line, last_hunk, last_entry)
    };

    if first_entry.id() != last_entry.id() {
        let has_description = matches!(first_entry.key(), Key::Entry(EntryKey::Description(_)));
        let total = last_entry.index_in_parent() - first_entry.index_in_parent() + 1;
        let entries = EntryCounts {
            has_description,
            files: total - usize::from(has_description),
        };

        let effective = nodes.level().min(first.level()).min(last.level());
        let (level, count) = match effective {
            Level::Token => (CrossEntryLevel::Token, nodes.count()),
            Level::Line => (CrossEntryLevel::Line, nodes.count()),
            Level::Hunk => (CrossEntryLevel::Hunk, nodes.count()),
            _ => (
                CrossEntryLevel::Hunk,
                if nodes.level() < Level::Hunk {
                    // A mixed hunkless + multi-hunk selection lowered via `l` selects whole entries.
                    nodes.nodes(tree).map(|entry| entry.children().len().max(1)).sum()
                } else {
                    nodes.count()
                },
            ),
        };

        return Some(DiffScope::CrossEntry { entries, level, count });
    }

    let entry = match first_entry.key() {
        Key::Entry(EntryKey::Description(_)) => EntryScope::Description,
        Key::Entry(EntryKey::File(path)) => EntryScope::File(path.clone()),
        _ => return None,
    };

    // A file without hunks stands as one hunk at the hunk level, so its node is at the entry level.
    let hunks = first_hunk.zip(last_hunk).map(|(first_hunk, last_hunk)| HunkRange {
        first: first_hunk.index_in_parent(),
        last: last_hunk.index_in_parent(),
        count: first_entry.children().len(),
    });

    let (lines, tokens) = match first_line.zip(last_line) {
        Some((first_line, last_line)) => match (first_line.key(), last_line.key()) {
            (Key::Line(first_key), Key::Line(last_key)) => {
                let lines = LineRange {
                    first: first_key,
                    last: last_key,
                };
                let tokens =
                    if nodes.level() == Level::Token && first.level() == Level::Token && last.level() == Level::Token {
                        if first_line.id() == last_line.id() {
                            Some(TokenRange::WithinLine {
                                first: first.index_in_parent(),
                                last: last.index_in_parent(),
                            })
                        } else {
                            Some(TokenRange::AcrossLines { count: nodes.count() })
                        }
                    } else {
                        None
                    };

                (Some(lines), tokens)
            }
            _ => (None, None),
        },
        None => (None, None),
    };

    Some(DiffScope::Single {
        entry,
        hunks,
        lines,
        tokens,
    })
}
