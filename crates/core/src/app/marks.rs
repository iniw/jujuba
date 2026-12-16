//! The review marks: loading them, toggling them for everything under the selection, and moving to the next node that
//! isn't reviewed. Also the switch to the next diff mode.

use std::{
    collections::{HashMap, HashSet},
    fmt, iter, mem,
    sync::Arc,
};

use itertools::{Either, Itertools as _, MinMaxResult};
use jujuba_keymap::ListKind;
use jujuba_model::{ChangeId, DiffMode, HunkId, RepoPath};
use jujuba_outline::{Key, Level, Node, Part, Tree, Within};
use jujuba_review::{
    ChangeMarks, ChangeMarksBuilder, CombinedFileMarks, CombinedFileSelection, CommentId, CommentTarget, FileMarks,
    Marks, ReviewedInChange, ReviewedVersion,
};

use crate::{
    app::{
        App, ChangesReview, CommitRange, Depth, Document, DocumentKey, Effect, ListItem, Loading, ReviewProgress,
        RewritesRequest, Selection, StoreState, StoredReview, TargetId,
        availability::Unavailability,
        notice::{Emptied, Info, Notice, Warning},
        placement::Under,
        search::SearchScope,
        text::plural,
    },
    commits::{CombinedMarkKey, CommitModel, DiffState, Entry, Revision, file_of},
    content::ShapeBody,
};

impl App {
    /// Whether the hunk `hunk` of the file at `path` of the commit of `change` is reviewed. The hunk of a version of
    /// the commit counts as reviewed when the commit has a mark for the same lines of the same file, since marks belong
    /// to content.
    pub(crate) fn is_hunk_reviewed(
        &self,
        change: &ChangeId,
        path: &jujuba_model::RepoPath,
        hunk: jujuba_model::HunkId,
    ) -> bool {
        self.marks
            .of(change)
            .is_some_and(|reviewed| reviewed.is_hunk_reviewed(path, hunk))
    }

    /// Whether `hunk` of the file at `file_index` in `model` (either a single commit or a combined diff) is reviewed,
    /// or `None` while the marks of one of a combined diff's commits aren't loaded yet.
    pub(crate) fn is_commit_hunk_reviewed(&self, model: &CommitModel, file_index: usize, hunk: HunkId) -> Option<bool> {
        if model.is_combined() {
            self.is_combined_hunk_reviewed(model, file_index, hunk)
        } else {
            let file = model.files().get(file_index)?;

            Some(self.is_hunk_reviewed(&model.change, &file.path, hunk))
        }
    }

    /// Whether `hunk` of the file at `file_index` in a combined `model` is reviewed, or `None` while the marks of one
    /// of its commits aren't loaded yet.
    pub(crate) fn is_combined_hunk_reviewed(
        &self,
        model: &CommitModel,
        file_index: usize,
        hunk: HunkId,
    ) -> Option<bool> {
        let first = model.combined_first()?;
        let combined_file = model.combined_files()?.get(file_index)?;
        let file = model.files().get(file_index)?;
        let commits = self.commits();

        match combined_file.mark_key.as_ref()? {
            CombinedMarkKey::Group(group) => {
                // Fast O(1) path for rendering: `ListedDocument::progress` is already refreshed before `view::draw`,
                // so a known, incomplete file progress proves not all constituent commits are complete without
                // re-scanning them per visible hunk header.
                if let Some(file_progress) = self
                    .documents
                    .combined_progress(model.revision(), self.progress.revision(), self.combined_marks_revision)
                    .and_then(|progress| progress.files.get(file_index).copied())
                {
                    if !file_progress.is_known() {
                        return None;
                    }

                    if file_progress.is_complete() {
                        return Some(true);
                    }

                    return Some(self.marks.is_combined_hunk_reviewed(group, &file.path, hunk));
                }

                let all_commits_complete = self.progress.are_commit_files_complete(
                    first,
                    group,
                    &combined_file.commit_files,
                    commits,
                    &self.marks,
                )?;

                Some(all_commits_complete || self.marks.is_combined_hunk_reviewed(group, &file.path, hunk))
            }
            CombinedMarkKey::Direct { commit, path } => {
                let change = &commits.get(first + commit)?.change;

                Some(self.marks.of(change)?.is_hunk_reviewed(path, hunk))
            }
        }
    }

    pub(super) fn review_loaded(&mut self, result: Result<StoredReview, jujuba_store::Error>) {
        match result {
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
                self.marks.load_combined(review.combined_marks);
                self.combined_marks_revision = Revision::next();
                self.combined_keys_revision = Revision::next();
                self.store = StoreState::Open;
            }
            Err(error) => {
                self.store = StoreState::Unavailable;
                self.report(&error);
            }
        }

        // The stack may have arrived while the store was opening, which asked for no marks, coverage, or rewrites.
        self.load_changes();
        self.find_rewrites();
        self.update_coverage();
    }

    pub(super) fn changes_loaded(&mut self, result: Result<ChangesReview, jujuba_store::Error>) {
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
        result: Result<Vec<(ChangeId, ChangeId)>, jujuba_repo::RewritesError>,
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

    /// Toggles the marks of what [`mark_scope`](Self::mark_scope) names. A mark also moves to the next unreviewed
    /// thing: the list's next item, or else the next unreviewed node at the selection's level (including within a
    /// combined document of several commits). It closes extend mode after a mark, because the next unreviewed node
    /// becomes the whole selection, and also after an unmark, so that `r` leaves the same mode either way.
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

            self.stop_extending();
            return;
        }

        let is_combined = scope == MarkScope::CombinedSelection;
        let to_mark = match scope {
            MarkScope::ListItems => self.list_marks(),
            MarkScope::CombinedSelection => self.selected_combined_marks(),
            MarkScope::Selection if self.stack.is_some() && self.selection.commits().is_none() => {
                Some(self.marks_under(iter::empty()))
            }
            MarkScope::Selection => self
                .selected_in_stack()
                .map(|nodes| self.marks_under(nodes.nodes(&self.stack_document.tree))),
        };
        let Some(to_mark) = to_mark else {
            return self.notify(Warning::SelectionLoading);
        };
        let Some(ToMark {
            marks,
            combined,
            versions,
        }) = to_mark
        else {
            return self.notify(Warning::DiffsLoading);
        };
        if marks.is_empty() && combined.is_empty() {
            return self.notify(Warning::NothingToReview);
        }

        let place = self.user_place();
        let Ok(toggled) = self.change_review(|review| review.toggle(marks, combined, versions)) else {
            return self.notify(Warning::ReviewLoading);
        };
        let marks = toggled.count;
        let summary = match toggled.marked {
            true => format!("marking {marks} reviewed"),
            false => format!("unmarking {marks}"),
        };
        self.record(summary, toggled.edits, place);
        self.refresh();

        // The list already moved to the next item during refresh.
        if self.list().is_none() && toggled.marked {
            if is_combined {
                if self.go_to_next_unreviewed_in_combined() == CombinedNext::Complete {
                    self.notify(Info::Emptied(Emptied::Review));
                }
            } else if !self.go_to_next_unreviewed() {
                self.notify(Info::Emptied(Emptied::Review));
            }
        }

        self.stop_extending();
    }

    /// Where `r` takes what it marks from, or why it is blocked: the selected items of any open list, the selected
    /// entries or hunks of a combined document of several commits, or else everything under the part of the selection
    /// that the keys move in the stack's document.
    ///
    /// Marks belong to the full commit, so nothing is marked on a historical version of a commit.
    pub(super) fn mark_scope(&self) -> Result<MarkScope, Unavailability> {
        if self.selection.entry().is_some() {
            return Err(Unavailability::MarkOnVersion);
        }
        if let Some(list) = self.list() {
            let range = list.selected_range();
            match list.kind() {
                ListKind::Comments => {
                    if !range.is_empty() && !self.comments.has_markable(range) {
                        return Err(Unavailability::MarkMultipleCommitsInList);
                    }
                }
                ListKind::Search => match self.search_scope() {
                    Some(SearchScope::List(ListKind::Comments)) => {
                        if !range.is_empty() && !self.has_markable_in_search(range) {
                            return Err(Unavailability::MarkMultipleCommitsInList);
                        }
                    }
                    Some(SearchScope::Files { version: Some(_), .. } | SearchScope::Diff { version: Some(_), .. }) => {
                        return Err(Unavailability::MarkOnVersion);
                    }
                    _ => {}
                },
                ListKind::Unreviewed => {}
            }

            return Ok(MarkScope::ListItems);
        }

        match (
            self.selection.depth(),
            self.selection.commits().map(CommitRange::is_one),
        ) {
            (Depth::Files | Depth::Diff, Some(false)) => Ok(MarkScope::CombinedSelection),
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

        let (start, end) = match selection.at(tree, level).minmax_by(review_order) {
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
    fn marks_under<'t>(&self, units: impl IntoIterator<Item = Node<'t, HunkId>>) -> Option<ToMark> {
        let commits = self.commits();
        let at = |unit: Node<'t, HunkId>, level: Level| {
            unit.descendants(level)
                .chain(unit.ancestor(level).filter(|_| unit.level() > level))
        };
        let mut pending = false;
        let mut seen_entries = HashSet::new();
        let hunks = units
            .into_iter()
            .map_while(|unit| {
                let has_pending = at(unit, Level::Entry)
                    .filter(|entry| seen_entries.insert(entry.id()))
                    .any(|entry| {
                        file_of(commits, entry).is_some_and(|(_, file)| matches!(file.diff, DiffState::Pending))
                    });
                if has_pending {
                    pending = true;
                    return None;
                }

                Some(at(unit, Level::Hunk))
            })
            .flatten()
            .unique_by(|node| node.id());

        let (marks, versions) = group_marks(commits, hunks);
        if pending {
            return None;
        }

        Some(ToMark {
            marks,
            combined: Vec::new(),
            versions,
        })
    }

    /// The marks that `r` toggles for the selected entries or hunks of the open combined document. Returns `None`
    /// while the combined document or selection is still loading, or `Some(None)` while a relevant diff is pending.
    fn selected_combined_marks(&self) -> Option<Option<ToMark>> {
        let scope = self.scope(&self.selection)?;
        let tree = &scope.document.tree;
        let nodes = self.selection.nodes().filter(|nodes| nodes.is_in(tree))?;
        let listed = scope.listed?;
        let (DocumentKey::Combined(range), Loading::Listed) = (&listed.key, &listed.loading) else {
            return None;
        };

        Some(self.combined_marks_under(scope.document, range.first, nodes.nodes(tree)))
    }

    /// The marks that `r` toggles for `units`, nodes of the combined document `doc` starting at stack commit `first`:
    /// files keyed by [`CombinedMarkKey::Direct`] map to per-commit marks, and files keyed by
    /// [`CombinedMarkKey::Group`] map to [`CombinedFileSelection`]s. Returns `None` while any touched combined or
    /// constituent commit diff is still pending.
    fn combined_marks_under<'t>(
        &self,
        doc: &'t Document,
        first: usize,
        units: impl IntoIterator<Item = Node<'t, HunkId>>,
    ) -> Option<ToMark> {
        let model = doc.commits.first()?;
        let combined_files = model.combined_files()?;
        let commits = self.commits();
        let at = |unit: Node<'t, HunkId>, level: Level| {
            unit.descendants(level)
                .chain(unit.ancestor(level).filter(|_| unit.level() > level))
        };

        let mut pending = false;
        let mut seen_entries = HashSet::new();
        let mut by_file: Vec<(usize, Vec<HunkId>, HashSet<HunkId>)> = Vec::new();
        let mut file_positions: HashMap<usize, usize> = HashMap::new();

        for unit in units {
            let has_pending = at(unit, Level::Entry)
                .filter(|entry| seen_entries.insert(entry.id()))
                .any(|entry| self.combined_entry_is_pending(model, first, entry.index_in_parent()));

            if has_pending {
                pending = true;
                break;
            }

            for hunk in at(unit, Level::Hunk) {
                let (Some(entry), Key::Hunk(hunk_id)) = (hunk.ancestor(Level::Entry), hunk.key()) else {
                    continue;
                };

                let file_index = entry.index_in_parent();
                let pos = *file_positions.entry(file_index).or_insert_with(|| {
                    by_file.push((file_index, Vec::new(), HashSet::new()));
                    by_file.len() - 1
                });

                if by_file[pos].2.insert(*hunk_id) {
                    by_file[pos].1.push(*hunk_id);
                }
            }
        }

        if pending {
            return None;
        }

        let mut single_marks = ChangeMarksBuilder::default();
        let mut combined_selections: Vec<CombinedFileSelection> = Vec::new();
        let mut versions: Vec<(ChangeId, ReviewedVersion)> = Vec::new();
        let mut version_seen: HashSet<ChangeId> = HashSet::new();

        for (file_index, selected, _) in by_file {
            let (Some(file), Some(combined_file)) = (model.files().get(file_index), combined_files.get(file_index))
            else {
                continue;
            };
            let Some(all_hunks) = file.hunk_ids().map(itertools::Itertools::collect_vec) else {
                continue;
            };

            for source in &combined_file.commit_files {
                if let Some(commit) = commits.get(first + source.commit)
                    && !version_seen.contains(&commit.change)
                    && let Some(version) = commit.current_version()
                {
                    version_seen.insert(commit.change.clone());
                    versions.push((commit.change.clone(), version.clone()));
                }
            }

            match combined_file.mark_key.as_ref() {
                Some(CombinedMarkKey::Group(group)) => {
                    let mut commit_marks = ChangeMarksBuilder::default();
                    let mut all_commit_diffs_ready = !combined_file.commit_files.is_empty();

                    for source in &combined_file.commit_files {
                        let Some(commit) = commits.get(first + source.commit) else {
                            all_commit_diffs_ready = false;
                            continue;
                        };
                        let Some((_, commit_file)) = commit.file(&source.path) else {
                            all_commit_diffs_ready = false;
                            continue;
                        };
                        let Some(hunks) = commit_file.hunk_ids() else {
                            all_commit_diffs_ready = false;
                            continue;
                        };

                        commit_marks.push(&commit.change, &source.path, hunks);
                    }

                    combined_selections.push(CombinedFileSelection {
                        group: group.clone(),
                        path: file.path.clone(),
                        selected,
                        all_hunks,
                        commit_marks: commit_marks.finish(),
                        all_commit_diffs_ready,
                    });
                }
                Some(CombinedMarkKey::Direct { commit, path }) => {
                    if let Some(commit) = commits.get(first + commit) {
                        single_marks.push(&commit.change, path, selected);
                    }
                }
                None => {}
            }
        }

        Some(ToMark {
            marks: single_marks.finish(),
            combined: combined_selections,
            versions,
        })
    }

    /// The nodes of the combined search document selected in the open search list.
    pub(super) fn combined_search_selected_nodes(&self) -> impl Iterator<Item = Node<'_, HunkId>> {
        self.list().into_iter().flat_map(|list| {
            list.selected().flat_map(|item| {
                let ListItem::Match(found) = self.searched_item(&item) else {
                    return Either::Left(None.into_iter());
                };

                match self.match_part(found) {
                    Some(Part::Node(node)) => Either::Left(Some(node).into_iter()),
                    Some(Part::Folder(folder)) => Either::Right(folder.entries()),
                    None => Either::Left(None.into_iter()),
                }
            })
        })
    }

    /// The marks that `r` toggles for the selected items of the open list: stack nodes for unreviewed items, comments,
    /// and stack searches, or combined nodes for combined files/diff searches. Returns `None` while a combined search's
    /// document or matches are still loading, or `Some(None)` while a touched diff is pending.
    fn list_marks(&self) -> Option<Option<ToMark>> {
        let Some(list) = self.list() else {
            return Some(self.marks_under(iter::empty()));
        };

        fn push_part<'a>(part: Part<'a, HunkId>, out: &mut Vec<Node<'a, HunkId>>) {
            match part {
                Part::Node(node) => out.push(node),
                Part::Folder(folder) => out.extend(folder.entries()),
            }
        }

        if list.kind() == ListKind::Search && self.searches_combined() {
            if self.is_combined_search_loading() {
                return None;
            }

            let (first, doc) = self.search_combined_document()?;
            let nodes = self.combined_search_selected_nodes();

            return Some(self.combined_marks_under(doc, first, nodes));
        }

        let mut nodes = Vec::new();
        for item in list.selected() {
            match self.searched_item(&item) {
                ListItem::Unreviewed { .. } => {
                    if let Some(part) = self.item_part(&item) {
                        push_part(part, &mut nodes);
                    }
                }
                ListItem::Comment(id) => self.push_comment_mark_nodes(*id, &mut nodes),
                ListItem::Match(found) if self.searches_stack() => {
                    if let Some(part) = self.match_part(found) {
                        push_part(part, &mut nodes);
                    }
                }
                ListItem::Match(_) => {}
            }
        }

        Some(self.marks_under(nodes))
    }

    /// Pushes the stack nodes that `r` marks for the comment `id`: every target of the comment that maps to a node in
    /// the stack's document. Text targets on a multi-commit range belong to a combined diff rather than a single
    /// commit, so they have no stack node to mark.
    fn push_comment_mark_nodes<'a>(&'a self, id: CommentId, nodes: &mut Vec<Node<'a, HunkId>>) {
        let (Some(comment), Some(indices)) = (self.comments.get(id), self.comments.indices(id)) else {
            return;
        };
        let tree = &self.stack_document.tree;
        let commit = |index: usize| tree.root().child(index);

        for (target_index, target) in comment.targets.iter().enumerate() {
            match target {
                CommentTarget::Commits => {
                    nodes.extend(indices.clone().filter_map(commit));
                }
                CommentTarget::Description { change, .. } => {
                    if let Some(stack) = &self.stack
                        && let Some(index) = indices.clone().find(|&index| stack.change(index) == change)
                        && let Some(node) = self.description_node(index)
                    {
                        nodes.push(node);
                    }
                }
                CommentTarget::Directory(key) => {
                    for index in indices.clone() {
                        if let Some(folder) = commit(index).and_then(|c| c.folders().find(|f| f.key() == key)) {
                            nodes.extend(folder.entries());
                        }
                    }
                }
                CommentTarget::File { path, .. } => {
                    let mut path = path;
                    for index in indices.clone() {
                        let model = &self.stack_document.commits[index];
                        if let Ok(file_index) = model.files().binary_search_by(|file| file.path.cmp(path)) {
                            if let Some(node) = commit(index).and_then(|c| c.child(model.file_entry(file_index))) {
                                nodes.push(node);
                            }
                            if let Some(source) = &model.files()[file_index].copy_source {
                                path = &source.path;
                            }
                        }
                    }
                }
                CommentTarget::Text { path, .. } if comment.commits.is_one() => {
                    let target_id = TargetId {
                        comment: id,
                        index: target_index,
                    };
                    if let Some((commit_index, under)) = self.stack_document.placements.place_of(target_id)
                        && let Some(commit_node) = commit(commit_index)
                    {
                        let node = match under {
                            Under::Entry(entry) => commit_node.child(entry),
                            Under::Line { entry, hunk, .. } => commit_node
                                .child(entry)
                                .and_then(|entry| entry.child(hunk).or(Some(entry))),
                        };
                        if let Some(node) = node {
                            nodes.push(node);
                        }
                    } else {
                        let index = *indices.start();
                        let model = &self.stack_document.commits[index];
                        if let Ok(file) = model.files().binary_search_by(|file| file.path.cmp(path))
                            && matches!(model.files()[file].diff, DiffState::Pending)
                            && let Some(node) = commit(index).and_then(|c| c.child(model.file_entry(file)))
                        {
                            nodes.push(node);
                        }
                    }
                }
                CommentTarget::Text { .. } => {}
            }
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

    /// Moves the selection inside a range of several commits to the first unreviewed node at the selection's level
    /// (entries in the files pane; hunks, lines or tokens in the diff pane), wrapping within the range, and reports
    /// whether one was found, whether entries are still loading, or whether every combined hunk is reviewed.
    fn go_to_next_unreviewed_in_combined(&mut self) -> CombinedNext {
        let next = match self.next_unreviewed_in_combined() {
            CombinedNextNode::Found(next) => next,
            CombinedNextNode::Pending => return CombinedNext::Pending,
            CombinedNextNode::Complete => return CombinedNext::Complete,
        };
        let Some(commits) = self.selection.commits() else {
            return CombinedNext::Complete;
        };
        let selection = Selection::of_part(commits, Part::Node(next));
        self.selection = self.keeping_entries(selection);

        CombinedNext::Moved
    }

    /// The first unreviewed node at the selection's level inside the selected combined document, after the selection
    /// then wrapping around before it. Does not report [`CombinedNextNode::Complete`] while any entry in the combined
    /// document still has a [`DiffState::Pending`] diff.
    fn next_unreviewed_in_combined(&self) -> CombinedNextNode<'_> {
        let Some(scope) = self.scope(&self.selection) else {
            return CombinedNextNode::Complete;
        };
        let Some(listed) = scope.listed else {
            return CombinedNextNode::Complete;
        };
        let Some(model) = scope.document.commits.first() else {
            return CombinedNextNode::Complete;
        };
        let tree = &scope.document.tree;
        let Some(nodes) = self.selection.nodes().filter(|nodes| nodes.is_in(tree)) else {
            return CombinedNextNode::Complete;
        };
        let Some(within) = self.pane_within() else {
            return CombinedNextNode::Complete;
        };
        let selection_level = nodes.level();
        // Search at `Level::Hunk` when selecting lines or tokens so each hunk's review state is checked once rather
        // than once per line, then step down to the first line/token of the unreviewed hunk.
        let search_level = match selection_level {
            Level::Line | Level::Token => Level::Hunk,
            level => level,
        };

        let (start, end) = match nodes.at(tree, search_level).minmax_by(|a, b| a.cmp_in_document(*b)) {
            MinMaxResult::NoElements => return CombinedNextNode::Complete,
            MinMaxResult::OneElement(node) => (node, node),
            MinMaxResult::MinMax(start, end) => (start, end),
        };

        let progress = listed.progress();
        let is_entry_unreviewed = |entry: &Node<'_, HunkId>| {
            progress
                .and_then(|progress| progress.entry(entry.index_in_parent()))
                .is_none_or(|progress| !progress.is_complete())
        };

        enum EntryReview<'a> {
            AllReviewed,
            Combined(CombinedFileMarks<'a>),
            Direct(Option<ReviewedInChange<'a>>, &'a RepoPath),
            Unknown,
        }

        let first = model.combined_first();
        let commits = self.commits();
        let mut cached_entry: Option<(usize, EntryReview<'_>)> = None;

        let mut is_unreviewed = |node: &Node<'_, HunkId>| match node.level() {
            Level::Root | Level::Commit => progress.is_none_or(|progress| !progress.total.is_complete()),
            Level::Entry => is_entry_unreviewed(node),
            Level::Hunk => {
                let Some(entry) = node.ancestor(Level::Entry) else {
                    return true;
                };

                if !is_entry_unreviewed(&entry) {
                    return false;
                }

                let Key::Hunk(hunk) = node.key() else {
                    return true;
                };

                let file_index = entry.index_in_parent();
                let review = match &cached_entry {
                    Some((cached, review)) if *cached == file_index => review,
                    _ => {
                        let state = (|| {
                            let first = first?;
                            let combined_file = model.combined_files()?.get(file_index)?;
                            let file = model.files().get(file_index)?;

                            match combined_file.mark_key.as_ref()? {
                                CombinedMarkKey::Group(group) => {
                                    // We already checked `!is_entry_unreviewed(&entry)` above: if `progress` is known
                                    // for this file, it is incomplete, so `all_complete` is already known to be false.
                                    let known_incomplete = progress
                                        .and_then(|progress| progress.entry(file_index))
                                        .is_some_and(jujuba_review::Progress::is_known);

                                    let all_complete = if known_incomplete {
                                        false
                                    } else {
                                        self.progress.are_commit_files_complete(
                                            first,
                                            group,
                                            &combined_file.commit_files,
                                            commits,
                                            &self.marks,
                                        )?
                                    };

                                    if all_complete {
                                        Some(EntryReview::AllReviewed)
                                    } else {
                                        Some(EntryReview::Combined(self.marks.combined_file_marks(group, &file.path)))
                                    }
                                }
                                CombinedMarkKey::Direct { commit, path } => {
                                    let change = &commits.get(first + commit)?.change;

                                    Some(EntryReview::Direct(self.marks.of(change), path))
                                }
                            }
                        })()
                        .unwrap_or(EntryReview::Unknown);

                        &cached_entry.insert((file_index, state)).1
                    }
                };

                match review {
                    EntryReview::AllReviewed => false,
                    EntryReview::Combined(direct) => !direct.contains(*hunk),
                    EntryReview::Direct(Some(reviewed), path) => !reviewed.is_hunk_reviewed(path, *hunk),
                    EntryReview::Direct(None, _) | EntryReview::Unknown => true,
                }
            }
            Level::Line | Level::Token => unreachable!("search_level is at most Level::Hunk"),
        };

        let next = match (&within, search_level) {
            (Within::Entries { tree, entries }, Level::Hunk) => {
                let end_entry = end.ancestor(Level::Entry);
                let start_entry = start.ancestor(Level::Entry);

                // Remaining hunks in `end`'s entry, then later unreviewed entries in `within`, then earlier unreviewed
                // entries in `within`, then earlier hunks in `start`'s entry — skipping complete entries in O(1).
                let after_in_end = end_entry
                    .into_iter()
                    .filter(is_entry_unreviewed)
                    .flat_map(|entry| entry.descendants(Level::Hunk))
                    .skip_while(|node| node.cmp_in_document(end).is_le());
                let after_entries = entries
                    .at(tree, Level::Entry)
                    .filter(|entry| end_entry.is_none_or(|e| entry.cmp_in_document(e).is_gt()))
                    .filter(is_entry_unreviewed)
                    .flat_map(|entry| entry.descendants(Level::Hunk));
                let before_entries = entries
                    .at(tree, Level::Entry)
                    .take_while(|entry| start_entry.is_none_or(|s| entry.cmp_in_document(s).is_lt()))
                    .filter(is_entry_unreviewed)
                    .flat_map(|entry| entry.descendants(Level::Hunk));
                let before_in_start = start_entry
                    .into_iter()
                    .filter(is_entry_unreviewed)
                    .flat_map(|entry| entry.descendants(Level::Hunk))
                    .take_while(|node| node.cmp_in_document(start).is_lt());

                after_in_end
                    .chain(after_entries)
                    .chain(before_entries)
                    .chain(before_in_start)
                    .find(&mut is_unreviewed)
            }
            _ => within
                .nodes_after(end, search_level)
                .chain(within.nodes_before(start, search_level))
                .find(&mut is_unreviewed),
        }
        .or_else(|| {
            let Within::Entries { tree, entries } = within else {
                return None;
            };
            let [_, last] = entries.runs_at(tree, Level::Entry).last()?;
            let commit = last.ancestor(Level::Commit)?;

            if !is_unreviewed(&commit) {
                return None;
            }

            let index = last.index_in_parent();

            commit
                .children()
                .skip(index + 1)
                .chain(commit.children().take(index))
                .filter(is_entry_unreviewed)
                .flat_map(|entry| entry.descendants(search_level))
                .find(&mut is_unreviewed)
        });

        match next {
            Some(node) => {
                let target = match selection_level {
                    Level::Line => node.children().next().unwrap_or(node),
                    Level::Token => node
                        .children()
                        .next()
                        .and_then(|line| line.children().next().or(Some(line)))
                        .unwrap_or(node),
                    _ => node,
                };

                CombinedNextNode::Found(target)
            }
            None => {
                let any_pending = model.files().iter().any(|file| matches!(file.diff, DiffState::Pending));
                if any_pending {
                    CombinedNextNode::Pending
                } else {
                    CombinedNextNode::Complete
                }
            }
        }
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

    /// The selected entries or hunks of a combined document of several commits.
    CombinedSelection,

    /// Everything under the part of the selection that the keys move in the stack's document.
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
    combined: Vec<CombinedFileSelection>,

    /// The versions of the changes of `marks` and `combined` that the marks review.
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
            if let Some(version) = commit.current_version() {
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

/// Outcome of advancing to the next unreviewed node in a combined document.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CombinedNext {
    Moved,
    Pending,
    Complete,
}

enum CombinedNextNode<'a> {
    Found(Node<'a, HunkId>),
    Pending,
    Complete,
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
