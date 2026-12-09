//! The review marks: loading them, toggling them for everything under the selection, and moving to the next node that
//! isn't reviewed. Also the switch to the next diff mode.

use std::{
    collections::{HashMap, HashSet},
    fmt, mem,
    sync::Arc,
};

use itertools::{Either, Itertools as _, MinMaxResult};
use keymap::ListKind;
use model::{ChangeId, DiffMode, HunkId, RepoPath};
use outline::{Key, Level, Node, NodeId, Part, Tree, Within};
use review::{ChangeMarks, CommentId, CommentTarget, FileMarks, Marks, ReviewedVersion};

use crate::{
    app::{
        App, ChangesReview, CommentedRow, CommitRange, Depth, Effect, ListItem, ReviewProgress, RewritesRequest,
        StoreState, StoredReview,
        availability::{Place, Unavailability},
        notice::{Emptied, Info, Notice, Warning},
        text::plural,
        undo::NotLoaded,
    },
    commits::{CommitModel, DiffState, Entry, file_of},
    content::ShapeBody,
};

impl App {
    /// Whether the hunk `hunk` of the file at `path` of the commit of `change` is reviewed. The hunk of a version of
    /// the commit counts as reviewed when the commit has a mark for the same lines of the same file, since marks belong
    /// to content.
    pub(crate) fn is_hunk_reviewed(&self, change: &ChangeId, path: &model::RepoPath, hunk: model::HunkId) -> bool {
        self.marks
            .of(change)
            .is_some_and(|reviewed| reviewed.is_hunk_reviewed(path, hunk))
    }

    pub(super) fn review_loaded(&mut self, result: Result<StoredReview, store::Error>) {
        let view_state = match result {
            Ok(review) => {
                self.named_changes = Arc::new(
                    review
                        .comments
                        .iter()
                        .flat_map(|comment| comment.commits.changes())
                        .cloned()
                        .chain(review.marked)
                        .collect(),
                );
                self.comments.replace(review.comments);
                self.search_history.restore(review.search_history.as_deref());
                self.store = StoreState::Open;

                review.view_state
            }
            Err(error) => {
                self.store = StoreState::Unavailable;
                self.report(&error);

                None
            }
        };
        self.view_state_loaded(view_state.as_deref());
        // The stack may have arrived while the store was opening, which asked for no marks and no rewrites.
        self.load_changes();
        self.find_rewrites();
    }

    pub(super) fn changes_loaded(&mut self, result: Result<ChangesReview, store::Error>) {
        match result {
            Ok(review) => {
                self.marks.load(
                    review.changes.iter().cloned(),
                    review.marks.marks,
                    review.marks.versions,
                );
                self.marks_changed_in(review.changes);
                self.refresh();
            }
            // The changes stay unloaded, so their progress stays unknown, and `r` refuses to mark them.
            Err(error) => self.report(&error),
        }
    }

    /// Asks the store for the marks of the changes of the stack that it didn't ask for yet.
    /// Without a store, which failed to open, the review is only in memory, so the changes start without marks.
    pub(super) fn load_changes(&mut self) {
        if self.store == StoreState::Opening {
            return;
        }

        // The marks of the changes that jj rewrote into the stack's commits count for those commits.
        let changes = self
            .commits()
            .iter()
            .map(|commit| &commit.change)
            .chain(self.rewritten.keys())
            .filter(|change| !self.mark_requests.contains(*change))
            .cloned()
            .collect_vec();
        if changes.is_empty() {
            return;
        }

        self.mark_requests.extend(changes.iter().cloned());

        if self.store == StoreState::Unavailable {
            self.marks.load(changes.iter().cloned(), Vec::new(), []);
            self.marks_changed.extend(changes);
        } else {
            self.effects.push(Effect::LoadChanges(changes));
        }
    }

    /// Records that the marks of `changes` changed or loaded, which changes the progress of their commits, of the
    /// commits that jj rewrote them into, and of the commits with carried files that have a step in them.
    pub(super) fn marks_changed_in(&mut self, changes: impl IntoIterator<Item = ChangeId>) {
        for change in changes {
            self.marks_changed
                .extend(self.rewritten.get(&change).into_iter().flatten().cloned());
            self.marks_changed.extend(self.marks.carriers_of(&change).cloned());
            self.marks_changed.insert(change);
        }
    }

    /// Asks a worker which of the changes that the review names jj rewrote into the commits of the stack, once the
    /// store read which changes those are.
    pub(super) fn find_rewrites(&mut self) {
        let Some(stack) = &self.stack else { return };
        if self.store == StoreState::Opening || self.named_changes.is_empty() {
            return;
        }

        self.awaits_rewrites = true;
        self.effects.push(Effect::FindRewrites(Box::new(RewritesRequest {
            generation: self.generation,
            stack: stack.stack.clone(),
            changes: self.named_changes.clone(),
        })));
    }

    /// Makes the marks and the comments of the changes that jj rewrote into the commits of the stack of `generation`,
    /// which `result` holds, count for those commits, or reports why the worker couldn't find them.
    pub(super) fn rewrites_found(
        &mut self,
        generation: u64,
        result: Result<Vec<(ChangeId, ChangeId)>, repo::RewritesError>,
    ) {
        // A newer stack asked again.
        if generation != self.generation {
            return;
        }

        self.awaits_rewrites = false;
        let found = match result {
            Ok(found) => found,
            Err(error) => {
                self.report(&error);
                self.notify_unreviewed();
                return;
            }
        };

        let mut rewritten: HashMap<ChangeId, Vec<ChangeId>> = HashMap::new();
        for (change, into) in found {
            rewritten.entry(change).or_default().push(into);
        }

        for into in rewritten.values_mut() {
            into.sort_unstable();
        }

        if rewritten == self.rewritten {
            // The commits that the changes went into may have new versions, whose carried files the app needs.
            self.find_folds();
            self.notify_unreviewed();
            return;
        }

        let old = mem::replace(&mut self.rewritten, rewritten);
        self.marks_changed
            .extend(old.into_values().chain(self.rewritten.values().cloned()).flatten());

        let mut into: HashMap<ChangeId, Vec<ChangeId>> = HashMap::new();
        for (change, commits) in &self.rewritten {
            for commit in commits {
                into.entry(commit.clone()).or_default().push(change.clone());
            }
        }

        self.marks.set_rewritten(into);
        self.comments.invalidate();
        self.load_changes();
        self.find_folds();
        self.refresh();
        self.notify_unreviewed();
    }

    /// Toggles the marks of what [`mark_scope`](Self::mark_scope) names. A mark also moves to the next thing that isn't
    /// reviewed: the list's next item, or else the next node at the selection's level, or the next entry in a range of
    /// several commits. It closes extend mode after a mark, because the next unreviewed node becomes the whole
    /// selection, and also after an unmark, so that `r` leaves the same mode either way.
    ///
    /// On an empty description, which has nothing to review, it moves to the next unreviewed node without marking
    /// anything.
    pub(super) fn toggle_reviewed(&mut self) {
        let Ok(scope) = self.mark_scope() else {
            return;
        };
        if scope == MarkScope::Selection && self.selects_empty_description() {
            if !self.go_to_next_unreviewed() {
                self.notify(Info::Emptied(Emptied::Review));
            }

            self.modes.stop_extending();
            return;
        }

        let is_combined = scope == MarkScope::EntriesInCommits;
        let units = match scope {
            MarkScope::ListItems => Some(self.list_units()),
            MarkScope::EntriesInCommits => self.entries_in_commits(),
            MarkScope::Selection => self
                .selected_in_stack()
                .map(|nodes| nodes.nodes(&self.stack_document.tree).collect_vec()),
        };
        let Some(units) = units else {
            return self.notify(Warning::SelectionLoading);
        };
        let Some(ToMark { marks, versions }) = self.marks_under(&units) else {
            return self.notify(Warning::DiffsLoading);
        };
        if marks.is_empty() {
            return self.notify(Warning::NothingToReview);
        }

        let sent = self.sent_comments_under(&units, scope);

        let place = self.user_place();
        let Ok((toggled, deleted)) = self.change_review(|review| {
            let toggled = review.toggle(marks, versions)?;
            let deleted = toggled.marked.then(|| review.delete(&sent)).flatten();

            Ok::<_, NotLoaded>((toggled, deleted))
        }) else {
            return self.notify(Warning::ReviewLoading);
        };
        let marks = toggled.count;
        let summary = match (toggled.marked, &deleted) {
            (true, None) => format!("marking {marks} reviewed"),
            (true, Some(_)) => format!(
                "marking {marks} reviewed and deleting {}",
                plural(sent.len(), "sent comment")
            ),
            (false, _) => format!("unmarking {marks}"),
        };
        self.record(summary, toggled.edits.into_iter().chain(deleted).collect(), place);
        self.refresh();

        // A list moved its cursor to its next item in the refresh, as the marked item left it, and said if it emptied.
        let emptied = match self.list() {
            Some(_) => self.unreviewed.is_empty(),
            None if toggled.marked => {
                let found = match is_combined {
                    true => self.go_to_next_unreviewed_in_combined(),
                    false => self.go_to_next_unreviewed(),
                };
                if !found {
                    self.notify(Info::Emptied(Emptied::Review));
                }

                !found
            }
            None => false,
        };
        if toggled.marked && !sent.is_empty() {
            self.notify(Info::DeletedSent {
                count: sent.len(),
                emptied,
            });
        }

        self.modes.stop_extending();
    }

    /// Where `r` takes what it marks from, or why it marks nothing: the selected items of the unreviewed list or of the
    /// search list, the selected entries in each commit of a range of several commits, or else everything under the
    /// part of the selection that the keys move.
    ///
    /// Nothing is marked in the comments list, which lists comments rather than what they are on, or in the evolution
    /// list, whose items are evolution entries. Marks belong to the full commit, so nothing is marked on an entry of a
    /// commit either, except the items of the unreviewed list, which are hunks and descriptions of the full commit
    /// whatever entry the panes show. Nothing is marked in the diff pane of several commits, whose nodes belong to no
    /// one commit, or in a stack without commits.
    pub(super) fn mark_scope(&self) -> Result<MarkScope, Unavailability> {
        let list = self.list().map(|list| list.kind());

        match list {
            Some(ListKind::Unreviewed) => return Ok(MarkScope::ListItems),
            Some(ListKind::Comments | ListKind::Evolution) => {
                return Err(Unavailability::Only(Place::PanesUnreviewedListAndSearchResults));
            }
            Some(ListKind::Search) | None => {}
        }

        if self.selection.entry().is_some() {
            return Err(Unavailability::Only(Place::FullCommit));
        }
        if list.is_some() {
            return Ok(MarkScope::ListItems);
        }
        if self.stack.is_some() && self.selection.commits().is_none() {
            return Err(Unavailability::NoCommits);
        }

        match (
            self.selection.depth(),
            self.selection.commits().map(CommitRange::is_one),
        ) {
            (Depth::Files, Some(false)) => Ok(MarkScope::EntriesInCommits),
            (Depth::Diff, None | Some(false)) => Err(Unavailability::Only(Place::OneCommitInDiffPane)),
            _ => Ok(MarkScope::Selection),
        }
    }

    /// The first node at the selection's level that isn't reviewed, in review order: after the selection in the pane of
    /// the keys, then before it, from the pane's start. At the token level, it is the first token of the line.
    ///
    /// Review order goes through the commits from the oldest to the newest, upwards in the stack pane, and through the
    /// entries, hunks, lines and tokens of each commit from top to bottom. So the stack pane wraps around from the
    /// newest commit to the oldest. After the files pane's commit comes the next newer commit, and after the entries
    /// that the diff pane shows come the later entries of their commit, then the earlier entries, then the newer
    /// commits. The search stops at the first node that isn't reviewed.
    pub(super) fn next_unreviewed(&self) -> Option<Node<'_, HunkId>> {
        let selection = self.selected_in_stack()?;
        let within = self.pane_within()?;
        let tree = &self.stack_document.tree;
        // A line is reviewed with its hunk, and the selection keeps its level, so at the token level it selects the
        // first token of the line.
        let level = match selection.level() {
            Level::Token => Level::Line,
            level => level,
        };

        let commits = &self.stack_document.commits;
        let (marks, progress) = (&self.marks, &self.progress);
        let commit_of = |node: Node<'_, HunkId>| node.ancestor(Level::Commit).map_or(0, Node::index_in_parent);
        // The newest commit comes first in the document, and last in review order.
        let review_order =
            |a: &Node<'_, HunkId>, b: &Node<'_, HunkId>| commit_of(*b).cmp(&commit_of(*a)).then(a.cmp_in_document(*b));

        let (start, end) = match selection.at(tree, level).into_iter().minmax_by(review_order) {
            MinMaxResult::NoElements => return None,
            MinMaxResult::OneElement(node) => (node, node),
            MinMaxResult::MinMax(start, end) => (start, end),
        };

        // Review order is document order inside a commit, and the stack pane goes through the commits in reverse.
        let (after, before) = match self.selection.depth() {
            Depth::Stack => (
                Either::Left(within.nodes_before(end, level).rev()),
                Either::Left(within.nodes_after(start, level).rev()),
            ),
            Depth::Files | Depth::Diff => (
                Either::Right(within.nodes_after(end, level)),
                Either::Right(within.nodes_before(start, level)),
            ),
        };

        let is_unreviewed = |&node: &Node<'_, HunkId>| needs_review(node, commits, marks, progress);
        let next = after
            .chain(before)
            .find(is_unreviewed)
            .or_else(|| {
                let Within::Entries { tree, entries } = within else {
                    return None;
                };

                let [_, last] = entries.runs_at(tree, Level::Entry).last()?;
                let commit = last.ancestor(Level::Commit)?;
                if !is_unreviewed(&commit) {
                    return None;
                }

                // Finish this commit before moving on. Check progress at the entry level so that wrapping past
                // reviewed files doesn't visit all of their hunks or lines again.
                let index = last.index_in_parent();

                commit
                    .children()
                    .skip(index + 1)
                    .chain(commit.children().take(index))
                    .filter(is_unreviewed)
                    .flat_map(|entry| entry.descendants(level))
                    .find(is_unreviewed)
            })
            .or_else(|| {
                if self.selection.depth() == Depth::Stack {
                    return None;
                }

                let commit = commit_of(end);

                commits_in_review_order(tree)
                    .skip_while(|node| node.index_in_parent() >= commit)
                    .flat_map(|node| node.descendants(level))
                    .find(is_unreviewed)
            })?;

        Some(match selection.level() {
            Level::Token => next.children().next().unwrap_or(next),
            _ => next,
        })
    }

    /// Switches every file to the next diff mode: semantic, then word, then line.
    pub(super) fn cycle_diff_mode(&mut self) {
        let mode = match self.diff_mode() {
            DiffMode::Semantic => DiffMode::Word,
            DiffMode::Word => DiffMode::Line,
            DiffMode::Line => DiffMode::Semantic,
        };
        self.view_options.diff_mode = mode;
        // A file that enters the semantic mode needs its semantic diff.
        self.highlighting.is_stale = true;

        // A file above the word diff's size limit only highlights whole lines, whatever the mode.
        let too_large = self
            .head_node()
            .ancestor(Level::Entry)
            .and_then(|entry| self.document().file_of(entry))
            .filter(|(_, file)| match file.diff.shape().map(|shape| &shape.body) {
                Some(ShapeBody::Text(text)) => !text.has_words,
                _ => false,
            })
            .map(|(_, file)| file.path.clone());
        self.notify(match too_large {
            Some(path) if mode != DiffMode::Line => Notice::from(Warning::TooLargeForWords(mode, path)),
            _ => Notice::from(Info::DiffMode(mode)),
        });
    }

    /// The marks that `r` toggles for `units`, nodes of the stack's document: those of the hunks under them, or that
    /// hold them, which are hunks of files and of descriptions, with the versions of their changes that the panes show.
    /// `None` while the diff of a file under them is pending, whose hunks aren't known yet.
    fn marks_under(&self, units: &[Node<'_, HunkId>]) -> Option<ToMark> {
        // The nodes at `level` under the units, or that hold them, each once.
        let at = |level: Level| {
            units
                .iter()
                .flat_map(move |&unit| {
                    unit.descendants(level)
                        .chain(unit.ancestor(level).filter(|_| unit.level() > level))
                })
                .unique_by(|node| node.id())
                .collect_vec()
        };
        let entries = at(Level::Entry);
        let is_pending = |&entry: &Node<'_, HunkId>| {
            file_of(self.commits(), entry).is_some_and(|(_, file)| matches!(file.diff, DiffState::Pending))
        };
        if entries.iter().any(is_pending) {
            return None;
        }

        let (marks, versions) = group_marks(self.commits(), at(Level::Hunk));

        Some(ToMark { marks, versions })
    }

    /// The sent comments that `r` deletes when it marks `units`, the nodes of the stack's document that stand for what
    /// `scope` names: those that show under what `r` marks, where a unit below a hunk stands for its hunk. A comment on
    /// commits shows under the row of the oldest commit of its range in the stack pane, a comment on a folder under the
    /// folder's row, which counts when `r` marks all of the folder, and another comment on one commit under the node of
    /// the stack's document that it is on. Another comment on several commits shows in the document of its range: it
    /// counts when `r` marks all of its commits, or in the files pane of a range of several commits, when it shows
    /// under the selected entries or folder there.
    fn sent_comments_under(&self, units: &[Node<'_, HunkId>], scope: MarkScope) -> Vec<CommentId> {
        let Some(stack) = &self.stack else {
            return Vec::new();
        };

        let root = self.stack_document.tree.root();
        let marked_nodes: HashSet<NodeId> = units
            .iter()
            .map(|&unit| unit.ancestor(Level::Hunk).unwrap_or(unit).id())
            .collect();
        let is_marked = |node: Node<'_, HunkId>| node.path().any(|node| marked_nodes.contains(&node.id()));
        let is_folder_marked = |commit: Node<'_, HunkId>, directory: &RepoPath| {
            (commit.folders())
                .find(|folder| folder.key() == directory)
                .is_some_and(|folder| folder.entries().all(is_marked))
        };
        let in_selected_rows = match scope {
            MarkScope::EntriesInCommits => self.comments_in_selected_rows(),
            MarkScope::ListItems | MarkScope::Selection => HashSet::new(),
        };

        // A comment under a marked unit is on the unit's commit.
        let changes = units
            .iter()
            .filter_map(|unit| unit.ancestor(Level::Commit))
            .map(|commit| stack.change(commit.index_in_parent()))
            .unique()
            .collect_vec();
        let (on_text, whole) = (
            self.comments.on(changes.iter().copied(), true),
            self.comments.on(changes, false),
        );
        let candidates = on_text
            .into_iter()
            .chain(whole)
            .filter_map(|id| Some((self.comments.rank(id)?, self.comments.get(id)?)))
            .sorted_unstable_by_key(|&(rank, _)| rank)
            .map(|(_, comment)| comment);

        candidates
            .filter(|comment| comment.sent)
            .filter(|comment| {
                let Some(mut indices) = self.comments.indices(comment.id) else {
                    return false;
                };
                match &comment.target {
                    CommentTarget::Commits => root.child(*indices.end()).is_some_and(is_marked),
                    _ if !comment.commits.is_one() => {
                        in_selected_rows.contains(&comment.id)
                            || indices.all(|index| {
                                root.child(index)
                                    .is_some_and(|commit| marked_nodes.contains(&commit.id()))
                            })
                    }
                    CommentTarget::Directory(directory) => root
                        .child(*indices.start())
                        .is_some_and(|commit| is_folder_marked(commit, directory)),
                    CommentTarget::Description { .. } | CommentTarget::File { .. } | CommentTarget::Text { .. } => {
                        self.comment_node(comment.id).is_some_and(is_marked)
                    }
                }
            })
            .map(|comment| comment.id)
            .collect()
    }

    /// The comments that show under the selected rows of the files pane in the document of the selection: under a
    /// selected file, or under a folder whose entries are all selected.
    fn comments_in_selected_rows(&self) -> HashSet<CommentId> {
        let Some(scope) = self.scope(&self.selection) else {
            return HashSet::new();
        };
        let (document, tree) = (scope.document, &scope.document.tree);
        let Some(nodes) = self.selection.nodes().filter(|nodes| nodes.is_in(tree)) else {
            return HashSet::new();
        };
        let selected: HashSet<NodeId> = nodes.nodes(tree).map(Node::id).collect();
        let is_selected = |node: Node<'_, HunkId>| selected.contains(&node.id());
        let Some(model) = document.commits.get(scope.bound.index_in_parent()) else {
            return HashSet::new();
        };

        let first = scope.listed.is_none().then(|| scope.bound.index_in_parent());
        let on_rows = self
            .files_pane_comments(model, first)
            .into_iter()
            .filter_map(|(row, id)| {
                let is_under = match row {
                    CommentedRow::Folder(directory) => (scope.bound.folders())
                        .find(|folder| folder.key() == directory)
                        .is_some_and(|folder| folder.entries().all(is_selected)),
                    CommentedRow::File(file) => scope.bound.child(model.file_entry(file)).is_some_and(is_selected),
                };
                is_under.then_some(id)
            });
        let on_text = (self.comments.on(model.changes(), true).into_iter())
            .filter_map(|id| self.comments.get(id))
            .filter(|comment| {
                (self.comment_node_in(document, comment.id))
                    .and_then(|node| node.ancestor(Level::Entry))
                    .is_some_and(is_selected)
            })
            .map(|comment| comment.id);

        on_rows.chain(on_text).collect()
    }

    /// The nodes of the stack's document that `r` marks for the selected items of the open list: the node of each, the
    /// entries of a folder, and for a comment on a range of several commits, its target in each commit of the range.
    /// The matches of a search of a range of several commits or of a version belong to no one commit, so they mark
    /// nothing.
    fn list_units(&self) -> Vec<Node<'_, HunkId>> {
        let Some(list) = self.list() else {
            return Vec::new();
        };

        let tree = &self.stack_document.tree;
        let part_nodes = |part: Part<'_, HunkId>| outline::Selection::part(part).nodes(tree).collect_vec();

        list.selected()
            .flat_map(|item| match self.searched_item(&item) {
                ListItem::Comment(id) => self.comment_units(*id),
                ListItem::Unreviewed { .. } => self.item_part(&item).map(part_nodes).unwrap_or_default(),
                ListItem::Match(found) if self.searches_stack() => {
                    self.match_part(found).map(part_nodes).unwrap_or_default()
                }
                ListItem::Match(_) | ListItem::Evolution { .. } => Vec::new(),
            })
            .collect()
    }

    /// The nodes of the stack's document that the comment `id` is on: the node or the folder that it is on, or for a
    /// comment on a range of several commits, its commits, its description, or its file or folder in each commit of the
    /// range that has it.
    fn comment_units(&self, id: CommentId) -> Vec<Node<'_, HunkId>> {
        let tree = &self.stack_document.tree;
        let Some(comment) = self.comments.get(id) else {
            return Vec::new();
        };
        if comment.commits.is_one() {
            return self
                .comment_item_part(id)
                .map(|part| outline::Selection::part(part).nodes(tree).collect_vec())
                .unwrap_or_default();
        }
        let (Some(stack), Some(mut indices)) = (&self.stack, self.comments.indices(id)) else {
            return Vec::new();
        };
        let commits = (indices.clone()).filter_map(|index| Some((tree.root().child(index)?, &self.commits()[index])));

        match &comment.target {
            CommentTarget::Commits => commits.map(|(commit, _)| commit).collect(),
            CommentTarget::Description { change, .. } => indices
                .find(|&index| stack.change(index) == change)
                .and_then(|index| self.description_node(index))
                .into_iter()
                .collect(),
            CommentTarget::Directory(key) => commits
                .filter_map(|(commit, _)| commit.folders().find(|folder| folder.key() == key))
                .flat_map(|folder| outline::Selection::part(Part::Folder(folder)).nodes(tree).collect_vec())
                .collect(),
            CommentTarget::File { path, .. } | CommentTarget::Text { path, .. } => commits
                .filter_map(|(commit, model)| {
                    let file = model.files().binary_search_by(|file| file.path.cmp(path)).ok()?;

                    commit.child(model.file_entry(file))
                })
                .collect(),
        }
    }

    /// Moves the selection to the first node at its level after the selection, in review order, that isn't reviewed,
    /// and returns whether there is one.
    fn go_to_next_unreviewed(&mut self) -> bool {
        let Some(next) = self.next_unreviewed() else {
            return false;
        };
        let selection = self.stack_part_selection(Part::Node(next));
        self.selection = self.keeping_entries(selection);

        true
    }

    /// Whether the part of the selection that the keys move is inside an empty description.
    fn selects_empty_description(&self) -> bool {
        let tree = &self.stack_document.tree;
        let Some(nodes) = self.selection.nodes().filter(|nodes| nodes.is_in(tree)) else {
            return false;
        };
        let (Some(anchor), Some(head)) = (
            nodes.anchor(tree).ancestor(Level::Entry),
            nodes.head(tree).ancestor(Level::Entry),
        ) else {
            return false;
        };
        if anchor.id() != head.id() {
            return false;
        }

        let commit = head
            .ancestor(Level::Commit)
            .and_then(|commit| self.stack_document.commits.get(commit.index_in_parent()));

        matches!(
            commit.and_then(|commit| commit.entry(head.index_in_parent())),
            Some(Entry::Description(description)) if description.is_empty()
        )
    }
}

/// Where `r` takes what it marks from, as [`App::mark_scope`] finds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MarkScope {
    /// Everything under the selected items of the open list.
    ListItems,

    /// The selected entries of a range of several commits, in each commit that has them.
    EntriesInCommits,

    /// Everything under the part of the selection that the keys move.
    Selection,
}

/// A number of descriptions and hunks, such as those that `r` marked, which displays as `1 description and 2 hunks`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MarkCount {
    pub descriptions: usize,
    pub hunks: usize,
}

impl MarkCount {
    pub(crate) fn total(self) -> usize {
        self.descriptions + self.hunks
    }
}

impl fmt::Display for MarkCount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let counts = [(self.descriptions, "description"), (self.hunks, "hunk")]
            .into_iter()
            .filter(|&(count, _)| count > 0)
            .map(|(count, noun)| plural(count, noun))
            .join(" and ");

        if counts.is_empty() {
            f.write_str("0 hunks")
        } else {
            f.write_str(&counts)
        }
    }
}

/// The hunks of `commit`, a commit of the stack's tree, that aren't reviewed, in review order: the hunk of its
/// description unless the description is empty, then the hunks of its files, where a file without hunks of text, such
/// as a binary file or a file that is only renamed, has one hunk for the whole file. These are the units that `r` marks
/// and that the progress counts, so the unreviewed list, which holds those of each commit from the oldest, holds
/// everything that is left to review.
pub(super) fn unreviewed_in_commit<'t>(
    commit: Node<'t, HunkId>,
    commits: &[CommitModel],
    marks: &Marks,
    progress: &ReviewProgress,
) -> impl Iterator<Item = Node<'t, HunkId>> {
    commit
        .descendants(Level::Hunk)
        .filter(move |&node| needs_review(node, commits, marks, progress))
}

/// The marks that `r` sets or removes, with the reviewed versions that they record.
struct ToMark {
    marks: Vec<ChangeMarks>,

    /// The versions of the changes of `marks` that the marks review.
    versions: Vec<(ChangeId, ReviewedVersion)>,
}

/// The commits of `tree` in review order, from the oldest to the newest.
fn commits_in_review_order(tree: &Tree<HunkId>) -> impl Iterator<Item = Node<'_, HunkId>> {
    tree.root().children().rev()
}

/// Whether something under `node` is left to review: a hunk that isn't marked, or a file whose hunks aren't known yet.
/// The hunk of a description is marked with the description's version, and that of an empty description, which has
/// nothing to review, is never left. A line is left with its hunk.
fn needs_review(node: Node<'_, HunkId>, commits: &[CommitModel], marks: &Marks, progress: &ReviewProgress) -> bool {
    let commit_progress = node
        .ancestor(Level::Commit)
        .and_then(|commit| progress.commit(commit.index_in_parent()));

    match node.level() {
        Level::Root | Level::Commit => commit_progress.is_some_and(|progress| !progress.total.is_complete()),
        Level::Entry => commit_progress
            .and_then(|progress| progress.entry(node.index_in_parent()))
            .is_some_and(|progress| !progress.is_complete()),
        Level::Hunk => match entry_of_hunk(commits, node) {
            Some((commit, Entry::File(file), id)) => !marks
                .of(&commit.change)
                .is_some_and(|reviewed| reviewed.is_hunk_reviewed(&file.path, id)),
            Some((commit, Entry::Description(description), _)) => {
                !description.is_empty()
                    && !marks
                        .of(&commit.change)
                        .is_some_and(|reviewed| reviewed.is_description_reviewed(description.hash))
            }
            None => true,
        },
        Level::Line | Level::Token => node
            .ancestor(Level::Hunk)
            .is_some_and(|hunk| needs_review(hunk, commits, marks, progress)),
    }
}

/// The marks of `hunks`, hunks of files and of descriptions of the tree of `commits`, grouped by change and file, in
/// document order, and the version of each of their changes that the panes show. An empty description has nothing to
/// review, so its hunk has no mark. A commit whose file still shows the diff of its versions in the previous stack
/// shows no one version, so its marks record none, and the version that the user last reviewed stays.
fn group_marks<'t>(
    commits: &[CommitModel],
    hunks: impl IntoIterator<Item = Node<'t, HunkId>>,
) -> (Vec<ChangeMarks>, Vec<(ChangeId, ReviewedVersion)>) {
    let mut changes: Vec<ChangeMarks> = Vec::new();
    let mut versions = Vec::new();
    let mut indices: HashMap<ChangeId, usize> = HashMap::new();
    let mut extra_descriptions = HashSet::new();
    // The index of the marks of `change`, the change of `commit`, in `changes`, which gets them if it doesn't have them
    // yet, with the version of the change that the marks review.
    let mut index_of = |changes: &mut Vec<ChangeMarks>, change: &ChangeId, commit: &CommitModel| {
        *indices.entry(change.clone()).or_insert_with(|| {
            changes.push(ChangeMarks {
                change: change.clone(),
                description_hash: None,
                files: Vec::new(),
            });
            let shows_outdated = commit
                .files()
                .iter()
                .any(|file| matches!(file.diff, DiffState::Outdated { .. }));

            if let Some(version) = &commit.details.version
                && !shows_outdated
            {
                versions.push((change.clone(), version.clone()));
            }

            changes.len() - 1
        })
    };

    for hunk in hunks {
        match entry_of_hunk(commits, hunk) {
            Some((commit, Entry::File(file), id)) => {
                let index = index_of(&mut changes, &commit.change, commit);

                match changes[index].files.last_mut() {
                    Some(marks) if marks.path == file.path => marks.hunks.push(id),
                    _ => changes[index].files.push(FileMarks {
                        path: file.path.clone(),
                        hunks: vec![id],
                    }),
                }
            }
            Some((commit, Entry::Description(description), _)) if !description.is_empty() => {
                let index = index_of(&mut changes, &commit.change, commit);

                match changes[index].description_hash {
                    None => changes[index].description_hash = Some(description.hash),
                    // Divergent copies share a change ID and can have different descriptions.
                    Some(hash)
                        if hash != description.hash
                            && extra_descriptions.insert((&commit.change, description.hash)) =>
                    {
                        changes.push(ChangeMarks {
                            change: commit.change.clone(),
                            description_hash: Some(description.hash),
                            files: Vec::new(),
                        });
                    }
                    Some(_) => {}
                }
            }
            Some((_, Entry::Description(_), _)) | None => {}
        }
    }

    (changes, versions)
}

/// The commit and the entry of `hunk`, a hunk of the tree of `commits`, with the hunk's ID.
fn entry_of_hunk<'c>(
    commits: &'c [CommitModel],
    hunk: Node<'_, HunkId>,
) -> Option<(&'c CommitModel, Entry<'c>, HunkId)> {
    let Key::Hunk(&id) = hunk.key() else {
        return None;
    };

    let commit = commits.get(hunk.ancestor(Level::Commit)?.index_in_parent())?;

    Some((commit, commit.entry(hunk.parent()?.index_in_parent())?, id))
}
