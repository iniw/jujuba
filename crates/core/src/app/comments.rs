//! The comments: where they show, their order, and yanking and deleting the comments of the selection.
//!
//! In keeping with the review model of [`super`], [`jujuba_store`] keeps each comment as the user wrote it without ever
//! pruning it. Where that [`jujuba_review::Comment`] appears in the current stack is derived fresh from jj's current state
//! rather than from past snapshots. A comment therefore follows the agent's rewrites, including rewrites made while the
//! app was closed, and reappears when its commits come back (such as after visiting another branch or running
//! `jj undo`):
//!
//! - Each change of its range is looked up in the stack, or else among the changes that jj rewrote into the commits of
//!   the stack, as `jj squash` does. The comment spans the commits found, and is out of view if there are none.
//! - Its file is at its path in those commits, or else at the path that jj's copy tracking finds for it, from the
//!   commit that the comment was written on to the newest commit of the span, such as after the agent renamed the file.
//! - Its text is searched for in the current version of the text, which for a range of several commits the commits'
//!   own diffs give. A comment whose text is gone shows as outdated.
//!
//! A comment on commits shows in the stack pane, under the row of the oldest commit of its range. A comment on a
//! description, a file or a folder shows in the document of its range and in the combined document of every larger
//! range that holds it, but not in the document of one commit of a larger range. A comment on text of a file shows only
//! in the document of its range, because another range shows other versions of the file.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    iter,
    ops::{Range, RangeInclusive},
};

use itertools::{Either, Itertools as _};
use jujuba_model::{ChangeId, CommitId, HunkId, LineNumber, RepoPath, Side};
use jujuba_outline::{EntryKey, Level, LineKey, Node, OwnedKey, Part, SelectionKeys, Step};
use jujuba_repo::{ContentId, FileVersion, Parent};
use jujuba_review::{
    Anchor, Body, ChangeRange, Comment, CommentId, CommentTarget, CommentTargets, Location, Markdown, TextVersion,
    in_review_order,
};

use crate::{
    app::{
        App, CommitPair, CommitRange, Depth, Document, Effect, Inside, Keys, LocateRequest, MovedFilesRequest, Nodes,
        Selection, StoreState, TextKind, YankError,
        notice::{Info, Warning},
        placement::{CommentPlacements, PlacedComments, PlacedTarget, Under},
        stack::StackModel,
        text::plural,
    },
    commits::{CommitModel, DiffState, Revision},
};

#[derive(Default)]
pub struct Yanks {
    current: Option<Yank>,
    waiting: VecDeque<(String, Yank)>,
    requested: VecDeque<Yank>,
}

struct Yank {
    comments: Vec<(CommentId, Body)>,
    place: super::undo::UserPlace,
}

/// One target of a comment, identified by its position in the selection it was written on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TargetId {
    pub comment: CommentId,
    pub index: usize,
}

/// The comments as the user wrote them, and how they show in the current stack.
#[derive(Default)]
pub struct Comments {
    /// The comments as the user wrote them, by ID, which is the order in which they were written.
    pub written: BTreeMap<CommentId, Comment>,

    pub head_changed: HashSet<CommentId>,

    /// The comments in view, as they show in the current stack, by ID. A comment that waits for a worker keeps how it
    /// showed before, so that it doesn't jump while the worker searches.
    shown: BTreeMap<CommentId, Shown>,

    /// Where a worker found the text of each comment, in the version of the text that it searched.
    located: HashMap<TargetId, (TextVersion, Option<Location>)>,

    /// The comments that a worker searches for, with the version of the text that it searches.
    locating: HashSet<(TargetId, TextVersion)>,

    /// The files that moved from a commit that comments were written on to a commit of a stack, by the two commits, or
    /// `None` while a worker looks for them.
    moved_files: HashMap<CommitPair, Option<MovedFiles>>,

    /// The revision of what the places of the comments depend on, besides the stack: the comments that the store read,
    /// the changes that jj rewrote into the stack, and the files that moved. A change to it places every comment again.
    pub inputs: Revision,

    /// The comments that the app places again even if nothing that [`PlacedFor`] holds changed: those whose text a
    /// worker found, and those that the user added. A comment that waits for a worker or a diff isn't among them,
    /// because what it waits for changes the inputs or the commit's model, or makes it stale, when it arrives.
    stale: HashSet<CommentId>,

    /// What the app last placed the comments for.
    placed_for: Option<PlacedFor>,

    /// The stack commits whose diffs arrived since the last placement.
    changed_commits: HashSet<usize>,

    /// The comments that the commits of the stack span, by the index of each commit, as the app placed them, so
    /// that a change to a commit's model places only the comments on the commit again.
    on_commits: Vec<BTreeSet<CommentId>>,

    /// The indices of the commits that each comment in view spans, newest first, as the app placed them. Where the
    /// stack has several copies of a divergent change, they tell which copy a comment is on, which its changes don't.
    indices: HashMap<CommentId, RangeInclusive<usize>>,

    /// A revision per change of the stack that comments show on, which changes when any comment on the change
    /// (including its body or yanked flag) changes, so that a commit's layout updates with its comments alone.
    revisions: HashMap<ChangeId, Revision>,

    /// The revision of the comments in view, which changes when any of them changes.
    revision: Revision,

    /// A revision per change that bumps only when shown comment membership, targets, or anchor places change (not on
    /// body edits or yanked toggles), so [`CommentPlacements`] skips recomputing unchanged placements.
    placement_revisions: HashMap<ChangeId, Revision>,

    /// The revision of shown comment placements across the stack.
    placement_revision: Revision,

    /// The comments in view on each change, by whether they are on text, as their ranges show them, so that finding
    /// the comments of some commits doesn't look through the others.
    on_changes: HashMap<ChangeId, [BTreeSet<CommentId>; 2]>,

    /// The comments in view as the comments list orders them: the open comments in review order, then the yanked ones
    /// in the same order. A comment that comes into view joins the order when it is refreshed.
    order: Vec<CommentId>,
    order_is_stale: bool,

    /// The index of each comment of `order` in it.
    ranks: HashMap<CommentId, usize>,

    /// Prefix sum of markable comments along `order` (`markable_prefix[i]` counts how many of `order[..i]` have at
    /// least one target that `r` can mark), so `mark_scope` checks any selection range in O(1).
    markable_prefix: Vec<usize>,

    /// The revision of the order, which changes when it does.
    order_revision: Revision,
}

impl Comments {
    pub fn commit_diffed(&mut self, index: usize) {
        if self.on_commits.get(index).is_some_and(|ids| !ids.is_empty()) {
            self.changed_commits.insert(index);
        }
    }

    /// The comment `id` as it shows in the current stack, together with how many of its targets are outdated.
    pub fn shown(&self, id: CommentId) -> Option<ShownComment<'_>> {
        self.shown.get(&id).map(|shown| ShownComment {
            comment: &shown.comment,
            outdated_count: shown.outdated_count,
        })
    }

    /// The comment `id` as it shows in the current stack.
    pub fn get(&self, id: CommentId) -> Option<&Comment> {
        self.shown.get(&id).map(|shown| &shown.comment)
    }

    /// The comment `id` as the user wrote it, which the store keeps.
    pub fn written(&self, id: CommentId) -> Option<&Comment> {
        self.written.get(&id)
    }

    /// The indices of the commits that the comment `id` spans, newest first, if it is in view.
    pub fn indices(&self, id: CommentId) -> Option<RangeInclusive<usize>> {
        self.indices.get(&id).cloned()
    }

    /// The first target of the comment that the stack shows.
    pub fn first_target(&self, comment: CommentId) -> Option<TargetId> {
        let index = self.shown.get(&comment)?.primary;

        Some(TargetId { comment, index })
    }

    pub fn target(&self, id: TargetId) -> Option<&CommentTarget> {
        self.get(id.comment)?.targets.get(id.index)
    }

    /// Where the target shows in the diff of the comment's commits.
    pub fn place(&self, id: TargetId) -> Option<&CommentPlace> {
        self.shown.get(&id.comment)?.places.get(id.index)?.as_ref()
    }

    pub fn outdated_count(&self, id: CommentId) -> usize {
        self.shown.get(&id).map_or(0, |shown| shown.outdated_count)
    }

    /// The comments in view, the open ones in review order, then the yanked ones.
    pub fn in_order(&self) -> impl Iterator<Item = ShownComment<'_>> {
        self.order.iter().filter_map(|&id| self.shown(id))
    }

    /// The IDs of the comments in the order of [`in_order`](Self::in_order), which are the items of the comments list.
    pub fn order(&self) -> &[CommentId] {
        &self.order
    }

    /// Whether `comment` has at least one target that `r` can mark from the comments list (anything other than a
    /// multi-commit text comment, whose combined diff may not be loaded).
    pub fn is_markable(comment: &Comment) -> bool {
        comment.commits.is_one()
            || comment
                .targets
                .iter()
                .any(|target| !matches!(target, CommentTarget::Text { .. }))
    }

    /// Whether any comment in `range` of [`order`](Self::order) is markable, in O(1).
    pub fn has_markable(&self, range: Range<usize>) -> bool {
        range.start < range.end
            && self.markable_prefix.get(range.end).copied().unwrap_or(0)
                > self.markable_prefix.get(range.start).copied().unwrap_or(0)
    }

    /// The revision of [`order`](Self::order).
    pub fn order_revision(&self) -> Revision {
        self.order_revision
    }

    /// The revision of the comments in view, which changes when any of them changes.
    pub fn all_revision(&self) -> Revision {
        self.revision
    }

    /// The revision of the comments that show on `change`, if any ever did.
    pub fn revision(&self, change: &ChangeId) -> Option<Revision> {
        self.revisions.get(change).copied()
    }

    /// The comments in view whose ranges are within `changes`, the commits of a commit model in the order of the
    /// stack, and that are on text if `on_text`, or else on commits, folders or whole files, each with its place and
    /// the indices in `changes` of its range's commits, in the order of their IDs. With `first`, the index in the
    /// stack of the first of `changes`, the comments are those whose commits are at the indices of `changes`, which
    /// tells apart the copies of a divergent change. The time grows with the comments on `changes` alone.
    pub fn within<'a>(
        &'a self,
        changes: &[ChangeId],
        first: Option<usize>,
        on_text: bool,
    ) -> impl Iterator<
        Item = (
            TargetId,
            &'a Comment,
            &'a CommentTarget,
            &'a CommentPlace,
            RangeInclusive<usize>,
        ),
    > {
        let index = |change: &ChangeId| changes.iter().position(|candidate| candidate == change);
        let range = move |comment: &Comment| match first {
            Some(first) => {
                let indices = self.indices.get(&comment.id)?;
                let range = indices.start().checked_sub(first)?..=indices.end().checked_sub(first)?;

                (*range.end() < changes.len()).then_some(range)
            }
            None => {
                let (newest, oldest) = (index(comment.commits.newest())?, index(comment.commits.oldest())?);

                Some(newest.min(oldest)..=newest.max(oldest))
            }
        };

        self.on(changes, on_text)
            .filter_map(move |id| {
                let shown = self.shown.get(&id)?;

                Some((shown, range(&shown.comment)?))
            })
            .flat_map(move |(shown, range)| {
                let comment = &shown.comment;

                comment
                    .targets
                    .iter()
                    .zip(&shown.places)
                    .enumerate()
                    .filter_map(move |(index, (target, place))| {
                        (target.anchor().is_some() == on_text).then_some((
                            TargetId {
                                comment: comment.id,
                                index,
                            },
                            comment,
                            target,
                            place.as_ref()?,
                            range.clone(),
                        ))
                    })
            })
    }

    /// The IDs of the comments in view whose ranges hold one of `changes`, unique and in the order of their IDs.
    pub fn on<'a, 'c>(
        &'a self,
        changes: impl IntoIterator<Item = &'c ChangeId>,
        on_text: bool,
    ) -> impl Iterator<Item = CommentId> + 'a {
        let mut sets = changes
            .into_iter()
            .filter_map(|change| self.on_changes.get(change))
            .map(|comments| comments[usize::from(on_text)].iter().copied());
        let Some(first) = sets.next() else {
            return Either::Left(Either::Left(iter::empty()));
        };
        let Some(second) = sets.next() else {
            return Either::Left(Either::Right(first));
        };

        Either::Right([first, second].into_iter().chain(sets).kmerge().dedup())
    }

    pub fn rank(&self, id: CommentId) -> Option<usize> {
        self.ranks.get(&id).copied()
    }

    pub fn order_is_stale(&self) -> bool {
        self.order_is_stale
    }

    /// Sorts the comments in view in review order, by commit from oldest to newest, then in canonical document order
    /// as `placements` places them, the open ones before the yanked ones.
    pub fn refresh_order(&mut self, commits: &[CommitModel], placements: &CommentPlacements) {
        self.order = in_review_order(
            commits.iter().map(|commit| &commit.change),
            self.shown.values().map(|shown| &shown.comment),
            |comment| {
                self.first_target(comment.id)
                    .and_then(|id| placements.slot_of(id))
                    .unwrap_or((usize::MAX, usize::MAX))
            },
        )
        // A stable sort keeps review order in each group.
        .sorted_by_key(|comment| comment.yanked)
        .map(|comment| comment.id)
        .collect();
        self.order_is_stale = false;
        self.order_revision = Revision::next();
        self.rank_order();
    }

    /// Replaces the comments with `stored`, as the store read them.
    pub fn replace(&mut self, stored: Vec<Comment>) {
        let ids = self.written.keys().copied().collect_vec();
        self.remove(&ids);
        self.written = stored.into_iter().map(|comment| (comment.id, comment)).collect();
        self.inputs = Revision::next();
    }

    /// Adds `comment`, new or restored, which shows once the app placed it.
    pub fn insert(&mut self, comment: Comment) {
        self.head_changed.insert(comment.id);
        self.stale.insert(comment.id);
        self.written.insert(comment.id, comment);
    }

    pub fn remove(&mut self, ids: &[CommentId]) {
        self.head_changed.extend(ids);
        for id in ids {
            self.indices.remove(id);
            if let Some(comment) = self.written.remove(id) {
                for index in 0..comment.targets.len() {
                    self.located.remove(&TargetId { comment: *id, index });
                }
            }
            self.stale.remove(id);
            self.set_shown(*id, None);
        }

        // The comments list loses the comments at once, so that its items are the comments that exist.
        self.order.retain(|id| !ids.contains(id));
        self.order_revision = Revision::next();
        self.rank_order();
    }

    /// Whether a worker searches for the text of a comment or looks for the files that moved under comments, after
    /// which the comments may show elsewhere.
    pub fn awaits_workers(&self) -> bool {
        !self.locating.is_empty() || self.moved_files.values().any(Option::is_none)
    }

    /// Records that something that the comments' places depend on, other than the stack, changed, so that the app
    /// places them again.
    pub fn invalidate(&mut self) {
        self.inputs = Revision::next();
    }

    /// Marks the comment `id` as yanked or open.
    pub fn set_yanked(&mut self, id: CommentId, yanked: bool) {
        self.update(id, true, |comment| comment.yanked = yanked);
    }

    pub fn set_body(&mut self, id: CommentId, body: jujuba_review::Body) {
        self.update(id, false, |comment| comment.body.clone_from(&body));
    }

    /// Shows the comment `id` as `shown`, or takes it out of view.
    fn set_shown(&mut self, id: CommentId, shown: Option<Shown>) {
        let old = match shown {
            Some(shown) => {
                self.touch_placements(&shown.comment.commits);

                let mut kinds = [false; 2];
                for target in shown.comment.targets.iter() {
                    kinds[usize::from(target.anchor().is_some())] = true;
                }
                for change in shown.comment.commits.changes() {
                    let index = self.on_changes.entry(change.clone()).or_default();
                    for (ids, present) in index.iter_mut().zip(kinds) {
                        if present {
                            ids.insert(id);
                        }
                    }
                }

                self.shown.insert(id, shown)
            }
            None => self.shown.remove(&id),
        };
        if let Some(old) = old {
            self.touch_placements(&old.comment.commits);

            for change in old.comment.commits.changes() {
                let Some(on_change) = self.on_changes.get_mut(change) else {
                    continue;
                };

                // A comment that still shows on the change stays.
                if self
                    .shown
                    .get(&id)
                    .is_none_or(|shown| !shown.comment.commits.changes().contains(change))
                {
                    for ids in on_change {
                        ids.remove(&id);
                    }
                }
            }
        }
    }

    /// Records the index of each comment of the order and its markable prefix sums.
    fn rank_order(&mut self) {
        self.ranks.clear();
        self.ranks
            .extend(self.order.iter().enumerate().map(|(rank, &id)| (id, rank)));
        self.markable_prefix.clear();
        self.markable_prefix.reserve(self.order.len() + 1);
        let mut markable = 0;
        self.markable_prefix.push(0);
        for &id in &self.order {
            if self.get(id).is_some_and(Self::is_markable) {
                markable += 1;
            }
            self.markable_prefix.push(markable);
        }
    }

    /// Records that the comments on `commits` changed in ways that affect layout and optionally review order.
    fn touch(&mut self, commits: &ChangeRange, affects_order: bool) {
        for change in commits.changes() {
            self.revisions.insert(change.clone(), Revision::next());
        }

        self.revision = Revision::next();
        if affects_order {
            self.order_is_stale = true;
        }
    }

    /// Records that comment placement membership, targets, or anchor lines on `commits` changed.
    fn touch_placements(&mut self, commits: &ChangeRange) {
        for change in commits.changes() {
            self.placement_revisions.insert(change.clone(), Revision::next());
        }
        self.placement_revision = Revision::next();
        self.touch(commits, true);
    }

    /// Changes the comment `id` as written and as shown with `edit`, which changes neither where it is nor where it
    /// shows.
    fn update(&mut self, id: CommentId, affects_order: bool, edit: impl Fn(&mut Comment)) {
        if let Some(comment) = self.written.get_mut(&id) {
            edit(comment);
        }

        if let Some(shown) = self.shown.get_mut(&id) {
            edit(&mut shown.comment);
            let commits = shown.comment.commits.clone();
            self.touch(&commits, affects_order);
        }
    }
}

impl PlacedComments for Comments {
    fn all_placement_revision(&self) -> Revision {
        self.placement_revision
    }

    fn placement_revision(&self, change: &ChangeId) -> Option<Revision> {
        self.placement_revisions.get(change).copied()
    }

    fn text_comments_within<'a>(
        &'a self,
        changes: &'a [ChangeId],
        first: usize,
    ) -> impl Iterator<Item = PlacedTarget<'a>> {
        self.within(changes, Some(first), true)
            .map(|(id, _, target, place, range)| PlacedTarget {
                id,
                target,
                line: place.line,
                outdated: place.outdated,
                range,
            })
    }
}

/// A comment currently shown in the stack, together with how many of its targets are outdated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShownComment<'a> {
    /// The comment, where its text is now.
    pub comment: &'a Comment,

    /// How many of the comment's targets changed since the user wrote the comment.
    pub outdated_count: usize,
}

impl ShownComment<'_> {
    /// Whether any target of the comment changed since the user wrote the comment.
    pub fn is_outdated(self) -> bool {
        self.outdated_count != 0
    }
}

/// Where a comment shows in the stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommentPlace {
    /// The line of its text, on the side of the comment, that the comment shows under, or `None` for the start of the
    /// text, or for a comment on a whole commit or file.
    pub line: Option<LineNumber>,

    /// Whether the comment's text changed since it was written.
    pub outdated: bool,
}

/// The row of the files pane that a comment on a folder or a whole file shows under.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CommentedRow<'a> {
    /// The folder of this directory.
    Folder(&'a RepoPath),

    /// The file at this index of the commit's files.
    File(usize),
}

impl App {
    /// Derives how each written comment shows in the current stack, as the module describes, and asks the workers for
    /// what it needs. A comment that waits for a worker keeps showing as before.
    pub fn place_comments(&mut self) {
        let Some(stack) = &self.stack else { return };
        if self.comments.written.is_empty() && self.comments.shown.is_empty() {
            self.comments.changed_commits.clear();
            return;
        }

        let placed_for = PlacedFor {
            inputs: self.comments.inputs,
            generation: self.generation,
        };
        let place_all = self.comments.placed_for != Some(placed_for);
        if !place_all && self.comments.changed_commits.is_empty() && self.comments.stale.is_empty() {
            return;
        }

        let comments = if place_all {
            self.comments.on_commits = vec![BTreeSet::new(); stack.stack.commits().len()];
            self.comments.indices.clear();

            Either::Left(self.comments.written.values())
        } else {
            Either::Right(
                self.comments
                    .changed_commits
                    .iter()
                    .flat_map(|&index| &self.comments.on_commits[index])
                    .chain(&self.comments.stale)
                    .unique()
                    .filter_map(|id| self.comments.written.get(id)),
            )
        };

        let mut requests = PlacementRequests::default();
        let mut spans = Vec::new();
        let mut changed = Vec::new();
        for comment in comments {
            let shown = self.comments.shown.get(&comment.id);
            let Some(span) = self.comment_span(stack, comment) else {
                if shown.is_some() {
                    changed.push((comment.id, None));
                }
                continue;
            };
            spans.push((comment.id, span.clone()));
            let commits = ChangeRange::new(span.clone().map(|index| stack.change(index).clone()).collect_vec())
                .expect("a comment in view spans commits");
            let mut targets = Vec::with_capacity(comment.targets.len());
            let mut places = Vec::with_capacity(comment.targets.len());
            let mut placing = false;
            for (index, target) in comment.targets.iter().enumerate() {
                let id = TargetId {
                    comment: comment.id,
                    index,
                };
                let derived = self.derive_target(stack, comment, id, target, &span, &mut requests);
                let (target, place) = match derived {
                    Derived::Shown(parts) => (parts.target(target), Some(parts.place)),
                    Derived::OutOfView => (target.clone(), None),
                    Derived::Pending => {
                        placing |= !matches!(
                            self.comment_head.status(id),
                            Some(crate::app::HeadStatus::Current(_) | crate::app::HeadStatus::Outdated)
                        );
                        match shown.filter(|shown| shown.comment.commits == commits) {
                            Some(shown) => (shown.comment.targets[index].clone(), shown.places[index]),
                            None => (target.clone(), None),
                        }
                    }
                };
                targets.push(target);
                places.push(place);
            }

            // When a rewrite moves a file out of the original range, keep the comment in the list so the
            // reviewer can still act on it. Inline placement needs an entry in that range.
            let primary = places.iter().position(Option::is_some).unwrap_or(0);
            let outdated_count = places
                .iter()
                .enumerate()
                .filter(|(index, place)| {
                    let id = TargetId {
                        comment: comment.id,
                        index: *index,
                    };
                    match self.comment_head.status(id) {
                        Some(crate::app::HeadStatus::Current(_)) => false,
                        Some(crate::app::HeadStatus::Outdated) => true,
                        _ => place.is_some_and(|place| place.outdated),
                    }
                })
                .count();
            let targets = CommentTargets::new(targets).expect("a comment has targets");
            if shown.is_none_or(|shown| {
                shown.comment.commits != commits
                    || shown.comment.targets != targets
                    || shown.places != places
                    || shown.outdated_count != outdated_count
                    || shown.placing != placing
            }) {
                changed.push((
                    comment.id,
                    Some(Shown {
                        comment: Comment {
                            commits,
                            targets,
                            ..comment.clone()
                        },
                        places,
                        primary,
                        outdated_count,
                        placing,
                    }),
                ));
            }
        }

        self.comments.changed_commits.clear();
        self.comments.stale.clear();

        for (id, span) in spans {
            for index in span.clone() {
                self.comments.on_commits[index].insert(id);
            }

            self.comments.indices.insert(id, span);
        }

        for (commits, index) in requests.moved_files {
            self.comments.moved_files.insert(commits.clone(), None);
            self.effects.push(Effect::FindMovedFiles(Box::new(MovedFilesRequest {
                stack: stack.stack.clone(),
                commits,
                index,
            })));
        }

        for request in requests.locate.into_values() {
            self.comments
                .locating
                .extend(request.anchors.iter().map(|(id, _)| (*id, request.version.clone())));
            self.effects.push(Effect::Locate(Box::new(request)));
        }

        for (id, shown) in changed {
            self.comments.set_shown(id, shown);
        }

        self.comments.placed_for = Some(placed_for);
    }

    pub fn comment_head_changed(&mut self, ids: impl IntoIterator<Item = CommentId>) {
        self.comments.stale.extend(ids);
    }

    /// Keeps where a worker found the comments `located` in `version` of their text.
    pub fn located(&mut self, version: TextVersion, located: Vec<(TargetId, Option<Location>)>) {
        for (id, location) in located {
            self.comments.locating.remove(&(id, version.clone()));

            if self.comments.written.contains_key(&id.comment) {
                self.comments.located.insert(id, (version.clone(), location));
                self.comments.stale.insert(id.comment);
            }
        }
    }

    /// Keeps the files that a worker found moved between the commits of `commits`, or reports why it couldn't look,
    /// after which the comments stay on their paths.
    pub fn moved_files_found(&mut self, commits: CommitPair, result: Result<MovedFiles, jujuba_repo::BackendError>) {
        let moved = result.unwrap_or_else(|error| {
            self.report(&error);

            Vec::new()
        });
        self.comments.moved_files.insert(commits, Some(moved));
        self.comments.invalidate();
    }

    /// Whether the store is still opening. Until it is done, the comments that it reads would replace a new comment or
    /// undo a deletion.
    pub fn is_store_opening(&self) -> bool {
        self.store == StoreState::Opening
    }

    /// Asks the host to put the comments of the selection or the comments list on the clipboard, as Markdown, or warns
    /// that there are none. [`yanked`](Self::yanked) records which comment bodies the clipboard received.
    pub fn yank_comments(&mut self) {
        let comments = self
            .comments_to_act_on()
            .filter_map(|id| Some((id, self.comments.get(id)?.body.clone())))
            .collect_vec();
        if comments.is_empty() {
            return self.notify(Warning::NoComments);
        }

        self.yanks.requested.push_back(Yank {
            comments,
            place: self.user_place(),
        });
        self.stop_extending();
        self.yank_checked_comments();
    }

    pub fn yank_checked_comments(&mut self) {
        while let Some(yank) = self.yanks.requested.front() {
            if self
                .comment_head
                .checks_pending(yank.comments.iter().map(|&(id, _)| id))
                || yank
                    .comments
                    .iter()
                    .any(|(id, _)| self.comments.shown.get(id).is_some_and(|shown| shown.placing))
            {
                break;
            }
            let yank = self.yanks.requested.pop_front().expect("the queue has a request");
            self.copy_comments(yank);
        }
    }

    fn copy_comments(&mut self, mut yank: Yank) {
        yank.comments.retain(|&(id, _)| self.comments.get(id).is_some());
        if yank.comments.is_empty() {
            return self.notify(Warning::NoComments);
        }
        let comments = yank
            .comments
            .iter()
            .map(|(id, body)| {
                let current = self.comments.get(*id).expect("the requested comment is in view");
                if current.body == *body {
                    Cow::Borrowed(current)
                } else {
                    Cow::Owned(Comment {
                        body: body.clone(),
                        ..current.clone()
                    })
                }
            })
            .collect_vec();

        let stack = self.commits().iter().map(|commit| &commit.change).collect_vec();
        let markdown = Markdown::new(
            &stack,
            comments.iter().map(Cow::as_ref),
            |comment| {
                self.stack_document
                    .placements
                    .slot_of(self.comments.first_target(comment.id).expect("the comment is in view"))
                    .unwrap_or((usize::MAX, usize::MAX))
            },
            |comment, index| {
                let id = TargetId {
                    comment: comment.id,
                    index,
                };
                self.markdown_target(comment, id)
            },
        )
        .to_string();
        if self.yanks.current.is_none() {
            self.yanks.current = Some(yank);
            self.effects.push(Effect::Yank(markdown));
        } else {
            self.yanks.waiting.push_back((markdown, yank));
        }
    }

    /// Marks the comments that the host put on a clipboard as yanked, or says why it couldn't.
    pub fn yanked(&mut self, result: Result<(), YankError>) {
        let Some(Yank { comments, place }) = self.yanks.current.take() else {
            return;
        };

        // Different hosts may report a result immediately or later. Wait for the current result before sending
        // the next request so a result can only refer to one yank.
        if let Some((markdown, yank)) = self.yanks.waiting.pop_front() {
            self.yanks.current = Some(yank);
            self.effects.push(Effect::Yank(markdown));
        }

        if let Err(error @ YankError::Failed { .. }) = &result {
            self.report(error);
            return;
        }

        let ids = comments
            .iter()
            .filter_map(|(id, body)| (self.comments.written(*id)?.body == *body).then_some(*id))
            .collect_vec();
        let yanked = self.change_review(|review| review.yank(&ids));
        self.record(
            format!("marking {} yanked", plural(ids.len(), "comment")),
            yanked.into_iter().collect(),
            place,
        );
        self.finish_recording();

        match result {
            Ok(()) => self.notify(Info::Yanked {
                copied: comments.len(),
                yanked: ids.len(),
            }),
            // The terminal may well have the text, as over SSH, where the system's clipboard isn't the user's.
            Err(error) => self.report(&error),
        }
    }

    /// Deletes the selected comments of the comments list, or the nearest comment of the selection, as one step that
    /// `u` undoes, or warns that there are none.
    pub fn delete_comments(&mut self) {
        let ids = match self.selected_comments_in_list() {
            Some(ids) => Either::Left(ids),
            None => Either::Right(self.comment_to_delete().into_iter()),
        }
        .collect_vec();
        if ids.is_empty() {
            self.notify(Warning::NoComments);
            return;
        }

        let place = self.user_place();
        let deleted = self.change_review(|review| review.delete(&ids));
        self.record(
            format!("deleting {}", plural(ids.len(), "comment")),
            deleted.into_iter().collect(),
            place,
        );
        self.stop_extending();
        self.notify(Info::Deleted(ids.len()));
    }

    /// The part of the stack's document that stands for the comment `id` in the comments list: the node that it is on,
    /// or else, for a comment on a folder or on a range of several commits, the range's newest commit, the description,
    /// or the file or the folder in the newest commit of the range that has it.
    pub fn comment_item_part(&self, id: CommentId) -> Option<Part<'_, HunkId>> {
        if let Some(node) = self.comment_node(id) {
            return Some(Part::Node(node));
        }

        let mut indices = self.comments.indices(id)?;
        let commit = |index: usize| self.stack_document.tree.root().child(index);

        match self.comments.target(self.comments.first_target(id)?)? {
            CommentTarget::Commits => commit(*indices.start()).map(Part::Node),
            CommentTarget::Description { change, .. } => {
                let stack = self.stack.as_ref()?;
                let index = indices.find(|&index| stack.change(index) == change)?;

                self.description_node(index).map(Part::Node)
            }
            CommentTarget::Directory(key) => indices
                .find_map(|index| commit(index)?.folders().find(|folder| folder.key() == key))
                .map(Part::Folder),
            CommentTarget::File { path, .. } | CommentTarget::Text { path, .. } => {
                let newest = *indices.start();
                indices
                    .find_map(|index| {
                        let model = &self.stack_document.commits[index];
                        let file = model.files().binary_search_by(|file| file.path.cmp(path)).ok()?;

                        commit(index)?.child(model.file_entry(file)).map(Part::Node)
                    })
                    .or_else(|| commit(newest).map(Part::Node))
            }
        }
    }

    /// The selection of the comment `id` as an item of the comments list. A comment on one commit selects the node or
    /// the folder that it is on, and a comment on a description selects it in its commit, since the document of a range
    /// of several commits has no descriptions. A comment on a range of several commits selects the range, and inside
    /// the range's combined document its target by its keys: the file or the folder, and the lines of a comment on
    /// text. The document finds those nodes once it has listed its files.
    pub fn comment_selection(&self, id: CommentId) -> Option<Selection> {
        let comment = self.comments.get(id)?;
        if comment.commits.is_one() {
            return Some(self.stack_part_selection(self.comment_item_part(id)?));
        }

        let stack = self.stack.as_ref()?;
        let indices = self.comments.indices(id)?;
        let commits = CommitRange::between(stack, *indices.end(), *indices.start());
        // The combined document has one commit, which stands for the range by its newest commit. The steps leave out
        // the indices, which the keys find, and the hunk, which the lines of a file are under.
        let path = |keys: &[OwnedKey<HunkId>]| {
            iter::once(OwnedKey::Commit(comment.commits.newest().clone()))
                .chain(keys.iter().cloned())
                .map(|key| Step {
                    key,
                    index_in_parent: None,
                })
                .collect_vec()
        };
        let keys = |anchor: Vec<Step<HunkId>>, head: Vec<Step<HunkId>>, level: Level| {
            Nodes::Awaiting(Keys::Document(SelectionKeys {
                anchor,
                head,
                level,
                ranges: Vec::new(),
            }))
        };
        let (entry, lines) = match self.comments.target(self.comments.first_target(id)?)? {
            CommentTarget::Commits => {
                return Some(Selection::new(commits, None, None, Depth::Stack));
            }
            CommentTarget::Description { .. } => {
                return Some(self.stack_part_selection(self.comment_item_part(id)?));
            }
            CommentTarget::Directory(key) => (OwnedKey::Folder(key.clone()), None),
            CommentTarget::File { path, .. } => (OwnedKey::Entry(EntryKey::File(path.clone())), None),
            CommentTarget::Text {
                path: file,
                side,
                anchor,
                ..
            } => {
                let entry = OwnedKey::Entry(EntryKey::File(file.clone()));
                let line = |number| path(&[entry.clone(), OwnedKey::Line(LineKey { side: *side, number })]);
                let lines = keys(line(anchor.range().start.line), line(anchor.last_line()), Level::Line);

                (entry, Some(lines))
            }
        };
        let entry = path(&[entry]);
        let depth = if lines.is_some() { Depth::Diff } else { Depth::Files };
        let inside = Inside {
            files: keys(entry.clone(), entry, Level::Entry),
            diff: lines,
        };

        Some(Selection::new(commits, None, Some(inside), depth))
    }

    /// The comments that the files pane shows for `model`, a commit of a document, each with the row that it shows
    /// under. They are the comments on folders and on whole files with a place, whose ranges are within the commits
    /// that `model` stands for. A comment on a file shows under the file of `model` that stands for the file at the
    /// comment's path in the newest commit of the comment's range that changes it.
    pub fn files_pane_comments<'a>(
        &'a self,
        model: &'a CommitModel,
        first: Option<usize>,
    ) -> impl Iterator<Item = (CommentedRow<'a>, TargetId)> + 'a {
        let changes = model.changes();
        let first = model.combined_first().or(first);

        self.comments
            .within(changes, first, false)
            .filter_map(|(id, _, target, _, range)| {
                let row = match target {
                    CommentTarget::Directory(folder) => CommentedRow::Folder(folder),
                    CommentTarget::File { path, .. } => CommentedRow::File(model.file_of(range, path)?),
                    CommentTarget::Commits | CommentTarget::Description { .. } | CommentTarget::Text { .. } => {
                        return None;
                    }
                };
                Some((row, id))
            })
    }

    /// The comments on commits that the stack pane shows, each with the index of the commit whose row it shows under:
    /// the oldest commit of its range.
    pub fn stack_pane_comments(&self) -> impl Iterator<Item = (usize, CommentId)> + '_ {
        self.comments
            .in_order()
            .filter(|shown| matches!(shown.comment.targets.first(), CommentTarget::Commits))
            .filter_map(|shown| Some((*self.comments.indices(shown.comment.id)?.end(), shown.comment.id)))
    }

    /// The node of the stack's document that the comment `id` is on, if the document shows it, as
    /// [`comment_node_in`](Self::comment_node_in) finds it.
    pub fn comment_node(&self, id: CommentId) -> Option<Node<'_, HunkId>> {
        self.comment_node_in(&self.stack_document, self.comments.first_target(id)?)
    }

    /// The node of `document` that the comment `id` is on, if the document has it: the commit or the file of a comment
    /// on a whole commit or file, and for a comment on text, the node that it shows under, or the token that holds the
    /// text's last character when the text isn't whole lines, or the entry of a file whose diff isn't known yet.
    pub fn comment_node_in<'d>(&self, document: &'d Document, id: TargetId) -> Option<Node<'d, HunkId>> {
        let target = self.comments.target(id)?;

        match target {
            CommentTarget::Commits | CommentTarget::File { .. } => return self.whole_comment_node(document, id),
            CommentTarget::Directory(_) => return None,
            CommentTarget::Description { .. } | CommentTarget::Text { .. } => {}
        }

        let (commit, under) = document.placements.place_of(id)?;
        let commit = document.tree.root().child(commit)?;
        let (entry, hunk, line) = match under {
            Under::Entry(entry) => return commit.child(entry),
            Under::Line { entry, hunk, line } => (commit.child(entry)?, hunk, line),
        };
        if entry.children().len() == 0 {
            return Some(entry);
        }

        let line = entry.child(hunk)?.child(line as usize)?;

        let token = target
            .anchor()
            .filter(|_| self.comments.place(id).is_some_and(|place| !place.outdated))
            .and_then(last_token);

        Some(token.and_then(|token| line.child(token)).unwrap_or(line))
    }

    /// The indices of the commit of `change` in `stack`, the copy whose ID is `written_on` where the stack has
    /// several copies of a divergent change, or else of the commits that jj rewrote it into.
    fn change_indices<'a>(
        &'a self,
        stack: &'a StackModel,
        change: &'a ChangeId,
        written_on: &CommitId,
    ) -> impl Iterator<Item = usize> + 'a {
        match stack.copy_index(change, written_on) {
            Some(index) => Either::Left(iter::once(index)),
            None => Either::Right(
                self.rewritten
                    .get(change)
                    .into_iter()
                    .flatten()
                    .filter_map(|into| stack.index_of(into)),
            ),
        }
    }

    /// The indices of the commits of `stack` that the range of `comment` resolves to, from the newest to the oldest,
    /// or `None` if the comment is out of view.
    fn comment_span(&self, stack: &StackModel, comment: &Comment) -> Option<RangeInclusive<usize>> {
        let (newest, oldest) = comment
            .commits
            .changes()
            .iter()
            .flat_map(|change| self.change_indices(stack, change, &comment.written_on))
            .minmax()
            .into_option()?;

        Some(newest..=oldest)
    }

    /// Derives how `comment` shows in `stack`, the current stack, where its range resolves to the commits at `span`,
    /// and adds what it needs from the workers to `requests`.
    fn derive_target<'a>(
        &'a self,
        stack: &'a StackModel,
        comment: &'a Comment,
        id: TargetId,
        target: &'a CommentTarget,
        span: &RangeInclusive<usize>,
        requests: &mut PlacementRequests,
    ) -> Derived<'a> {
        let (newest, oldest) = (*span.start(), *span.end());
        let models = &self.stack_document.commits[newest..=oldest];
        let mut parts = ShownParts {
            description: None,
            path: None,
            anchor: None,
            place: CommentPlace {
                line: None,
                outdated: false,
            },
        };

        let (written_path, is_directory) = match target {
            CommentTarget::File { path } | CommentTarget::Text { path, .. } => (Some(path), false),
            CommentTarget::Directory(path) => (Some(path), true),
            CommentTarget::Commits | CommentTarget::Description { .. } => (None, false),
        };
        if let Some(written_path) = written_path {
            let is_in_span = |path: &RepoPath| {
                models.iter().any(|model| match is_directory {
                    false => model.files().binary_search_by(|file| file.path.cmp(path)).is_ok(),
                    true => model.files().iter().any(|file| file.path.is_under(path)),
                })
            };
            let commit = &stack.stack.commits()[newest];
            let is_written_commit = comment.written_on == commit.metadata.commit_id && commit.shows_recorded_files();
            let path = if is_written_commit || is_in_span(written_path) {
                Cow::Borrowed(written_path)
            } else {
                let commits = CommitPair {
                    from: comment.written_on.clone(),
                    to: commit.metadata.commit_id.clone(),
                    snapshot: (!commit.shows_recorded_files()).then_some(self.generation),
                };
                let Some(moved) = self.comments.moved_files.get(&commits) else {
                    requests.moved_files.insert(commits, newest);
                    return Derived::Pending;
                };
                let Some(moved) = moved else {
                    return Derived::Pending;
                };
                match is_directory {
                    false => moved
                        .iter()
                        .find(|(from, _)| from == written_path)
                        .map_or(Cow::Borrowed(written_path), |(_, to)| Cow::Borrowed(to)),
                    // A directory moved when the files under it all moved to one other directory, with the same paths
                    // below it.
                    true => moved
                        .iter()
                        .filter_map(|(from, to)| {
                            let from: &str = from.as_ref();
                            let below = from.strip_prefix(written_path.as_ref() as &str)?.strip_prefix('/')?;
                            let to: &str = to.as_ref();
                            let dir = to.strip_suffix(below)?.strip_suffix('/')?;

                            (!dir.is_empty()).then(|| RepoPath::new(dir))
                        })
                        .all_equal_value()
                        .map_or(Cow::Borrowed(written_path), Cow::Owned),
                }
            };
            if !is_in_span(&path) {
                return Derived::OutOfView;
            }

            parts.path = Some(path);
        }

        match target {
            CommentTarget::Commits | CommentTarget::File { .. } | CommentTarget::Directory(_) => Derived::Shown(parts),
            CommentTarget::Description { change, anchor, .. } => {
                let Some(index) = self
                    .change_indices(stack, change, &comment.written_on)
                    .find(|index| span.contains(index))
                else {
                    return Derived::OutOfView;
                };
                parts.description = Some(stack.change(index));
                let Some(text) = self.stack_document.commits[index]
                    .description()
                    .map(|description| &description.text)
                else {
                    return Derived::OutOfView;
                };
                self.locate_comment(id, anchor, text.as_bytes(), || TextKind::Description, parts, requests)
            }
            CommentTarget::Text { side, anchor, .. } => {
                let path = parts.path.as_deref().expect("a comment on text has a path");
                let (path, content_id) = match self.text_versions(stack, span, path) {
                    TextVersions::Known { path, old, new } => (
                        path,
                        match side {
                            Side::Old => old,
                            Side::New => new,
                        },
                    ),
                    TextVersions::Pending => return Derived::Pending,
                    TextVersions::Unchanged => return Derived::OutOfView,
                    // The commits' diffs don't tell the versions of the range's diff, so the comment shows outdated at
                    // the start of its file.
                    TextVersions::Unknown => {
                        parts.anchor = Some(anchor);
                        parts.place.outdated = true;
                        return Derived::Shown(parts);
                    }
                };
                let Some(content_id) = content_id else {
                    // The side is gone, as the new side of a deleted file, so the text is gone too.
                    parts.anchor = Some(anchor);
                    parts.place.outdated = true;
                    return Derived::Shown(parts);
                };

                let kind = || TextKind::File(path.clone());

                self.locate_comment(id, anchor, content_id.as_ref(), kind, parts, requests)
            }
        }
    }

    /// Gives `parts`, those of the comment `id` on text written with `anchor`, the place of the text in `version`, the
    /// current version of a text of the kind `kind`. The text is where it was written if `version` is the version that
    /// it was written on, or else where a worker found it. If no worker has searched `version` yet, it adds the search
    /// to `requests`.
    fn locate_comment<'a>(
        &'a self,
        id: TargetId,
        anchor: &'a Anchor,
        version: &[u8],
        kind: impl FnOnce() -> TextKind,
        mut parts: ShownParts<'a>,
        requests: &mut PlacementRequests,
    ) -> Derived<'a> {
        parts.anchor = Some(anchor);
        if anchor.version().as_ref() == version {
            parts.place.line = Some(anchor.last_line());
            return Derived::Shown(parts);
        }
        let Some((_, location)) = self
            .comments
            .located
            .get(&id)
            .filter(|(located, _)| located.as_ref() == version)
        else {
            let version = TextVersion::new(version);
            if !self.comments.locating.contains(&(id, version.clone())) {
                let kind = kind();
                requests
                    .locate
                    .entry((kind.clone(), version.clone()))
                    .or_insert_with(|| LocateRequest {
                        kind,
                        version,
                        anchors: Vec::new(),
                    })
                    .anchors
                    .push((id, anchor.clone()));
            }
            return Derived::Pending;
        };
        parts.place = match location {
            Some(Location::SameVersion) => CommentPlace {
                line: Some(anchor.last_line()),
                outdated: false,
            },
            Some(Location::Moved(moved)) => {
                parts.anchor = Some(moved);

                CommentPlace {
                    line: Some(moved.last_line()),
                    outdated: false,
                }
            }
            Some(Location::Outdated { after }) => CommentPlace {
                line: *after,
                outdated: true,
            },
            // The search failed, such as for a text that the repository no longer has.
            None => CommentPlace {
                line: None,
                outdated: true,
            },
        };

        Derived::Shown(parts)
    }

    /// The versions of the file at `path` that the diff of the commits at `indices` of `stack` compares, as the
    /// commits' own diffs give them. For one commit, they are those of its diff, once that is ready. For several, they
    /// are the version before the oldest commit that changes the file, under the path that the file has there, which a
    /// rename in a newer commit changes, and the version after the newest commit that changes it. Those are the
    /// versions of the range's combined diff only if each commit of the range but the oldest has the next older one as
    /// its only parent.
    fn text_versions<'a>(
        &'a self,
        stack: &StackModel,
        indices: &RangeInclusive<usize>,
        path: &RepoPath,
    ) -> TextVersions<'a> {
        let (newest, oldest) = (*indices.start(), *indices.end());
        let models = &self.stack_document.commits[newest..=oldest];
        let file_at = |model: &'a CommitModel, path: &RepoPath| {
            let files = model.files();

            files
                .binary_search_by(|file| file.path.cmp(path))
                .ok()
                .map(|index| &files[index])
        };
        if newest == oldest {
            let Some(file) = file_at(&models[0], path) else {
                return TextVersions::Unchanged;
            };

            // A file whose current diff isn't ready shows its comments once it is.
            let Some(shape) = file.diff.current() else {
                return match file.diff {
                    DiffState::Failed(_) => TextVersions::Unknown,
                    _ => TextVersions::Pending,
                };
            };
            return TextVersions::Known {
                path: &file.path,
                old: shape.old_id.clone(),
                new: shape.new_id.clone(),
            };
        }

        let commits = stack.stack.commits();
        if !(newest..oldest).all(|index| commits[index].parents == [Parent::Stack(index + 1)]) {
            return TextVersions::Unknown;
        }

        let mut path = path;
        let mut files = models.iter().filter_map(|model| {
            let file = file_at(model, path)?;
            // The commits before a rename change the file under its earlier name.
            if let Some(source) = &file.copy_source {
                path = &source.path;
            }

            Some(file)
        });
        let Some(newest) = files.next() else {
            return TextVersions::Unchanged;
        };
        let oldest = files.last().unwrap_or(newest);
        let (old, new) = (oldest.key.before.as_ref(), newest.key.after.as_ref());
        if old == new {
            return TextVersions::Unchanged;
        }

        TextVersions::Known {
            path: &newest.path,
            old: old.map(FileVersion::content_id),
            new: new.map(FileVersion::content_id),
        }
    }

    /// The node of `document` that `comment`, a comment with a place on a whole commit or file, is on: the commit of
    /// the document that stands for commits that hold the comment's range, or the file in it that stands for the
    /// comment's, as [`files_pane_comments`](Self::files_pane_comments) finds it.
    fn whole_comment_node<'d>(&self, document: &'d Document, id: TargetId) -> Option<Node<'d, HunkId>> {
        let indices = self.comments.indices(id.comment)?;
        let is_stack = std::ptr::eq(document, &raw const self.stack_document);
        let index = if is_stack { *indices.start() } else { 0 };
        let model = document.commits.get(index)?;
        let commit = document.tree.root().child(index)?;
        let first = if let Some(first) = model.combined_first() {
            first
        } else if is_stack {
            index
        } else {
            let first = *indices.start();
            if self.stack.as_ref()?.change(first) != &model.change {
                return None;
            }

            first
        };
        let range = indices.start().checked_sub(first)?..=indices.end().checked_sub(first)?;
        if *range.end() >= model.changes().len() {
            return None;
        }

        match self.comments.target(id)? {
            CommentTarget::File { path, .. } => {
                let file = model.file_of(range, path)?;

                commit.child(model.file_entry(file))
            }
            _ => Some(commit),
        }
    }
}

/// The most lines of a comment that the diff pane shows.
pub const MAX_INLINE_LINES: usize = 12;

/// Text of an open inline comment's `line` (0-based), or `None` when `line` is the single-row overflow ellipsis at
/// `MAX_INLINE_LINES - 1`.
pub fn open_inline_line(body: &str, line: u32) -> Option<&str> {
    let mut lines = body.lines();

    match lines.nth(line as usize) {
        Some(_) if line as usize == MAX_INLINE_LINES - 1 && lines.next().is_some() => None,
        Some(text) => Some(text),
        None => Some(""),
    }
}

/// The inputs that require placing every comment again. Within a stack, changed diffs only affect comments on
/// their commits.
#[derive(Clone, Copy, PartialEq, Eq)]
struct PlacedFor {
    inputs: Revision,
    generation: u64,
}

/// The files that moved from one commit to another, each as its path in the first and its path in the second.
type MovedFiles = Vec<(RepoPath, RepoPath)>;

/// A comment in view.
struct Shown {
    /// The comment as it shows: on the changes of the stack that its range resolves to, at the current path of its
    /// file, and with the anchor that it has in the current version of its text.
    comment: Comment,

    places: Vec<Option<CommentPlace>>,
    primary: usize,
    outdated_count: usize,

    /// Whether an export needs a location that the placement worker has yet to find.
    placing: bool,
}

/// How a written comment shows in the current stack, as [`App::derive_target`] derives it.
enum Derived<'a> {
    Shown(ShownParts<'a>),
    OutOfView,

    /// The comment waits for a worker, a document's files or a diff, so it shows as before.
    Pending,
}

/// The parts of a comment that show differently from how it was written. They borrow what a [`Shown`] would copy, so
/// that the app copies them only for a comment whose parts changed.
struct ShownParts<'a> {
    /// The change of the commit whose description the comment is on.
    description: Option<&'a ChangeId>,

    /// The path of the file or the directory that the comment is on.
    path: Option<Cow<'a, RepoPath>>,

    /// The anchor of the comment's text in the current version of the text.
    anchor: Option<&'a Anchor>,

    place: CommentPlace,
}

impl ShownParts<'_> {
    /// The target at the path and text position where it shows in the comment's range.
    fn target(&self, target: &CommentTarget) -> CommentTarget {
        let mut target = target.clone();
        match &mut target {
            CommentTarget::Description { change, anchor, .. } => {
                if let Some(description) = self.description {
                    change.clone_from(description);
                }
                if let Some(shown) = self.anchor {
                    anchor.clone_from(shown);
                }
            }
            CommentTarget::Text { path, anchor, .. } => {
                if let Some(shown) = &self.path {
                    path.clone_from(shown);
                }
                if let Some(shown) = self.anchor {
                    anchor.clone_from(shown);
                }
            }
            CommentTarget::File { path } | CommentTarget::Directory(path) => {
                if let Some(shown) = &self.path {
                    path.clone_from(shown);
                }
            }
            CommentTarget::Commits => {}
        }

        target
    }
}

/// The versions of a file that the diff of some commits compares, as [`App::text_versions`] finds them.
enum TextVersions<'a> {
    /// The file has the path `path` in the newest commit, and the content IDs of the versions before and after the
    /// commits, where a version is `None` if the file doesn't exist there.
    Known {
        path: &'a RepoPath,
        old: Option<ContentId>,
        new: Option<ContentId>,
    },

    /// The diff of the file isn't ready.
    Pending,

    /// The commits don't change the file.
    Unchanged,

    /// The diffs of the commits don't tell the versions of their combined diff.
    Unknown,
}

/// The work that placing the comments asks the workers for.
#[derive(Default)]
struct PlacementRequests {
    /// The searches of comments in new versions of their texts, by text.
    locate: HashMap<(TextKind, TextVersion), LocateRequest>,

    /// The lookups of the files that moved between two commits, with the index of the second in the stack.
    moved_files: HashMap<CommitPair, usize>,
}

/// The index of the token of its last line that holds the last character of the text of `anchor`, if the text is
/// within lines, as the review tree splits the line into tokens.
pub fn last_token(anchor: &Anchor) -> Option<usize> {
    let end = anchor.range().end;
    let last_byte = end.byte.checked_sub(1).filter(|_| !anchor.is_whole_lines())?;
    let last_line = anchor.lines().split_terminator('\n').next_back()?;

    jujuba_diff::words(last_line).position(|word| word.contains(&last_byte))
}
