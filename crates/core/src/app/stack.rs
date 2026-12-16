//! The stack under review: what the app makes of each new stack, the diffs that it asks the workers for, and the full
//! diffs that it keeps for the commits around the selected commit.

use std::{
    collections::{HashMap, HashSet},
    iter, mem,
    sync::Arc,
};

use itertools::{Either, Itertools as _};
use jujuba_model::{ChangeId, CommitId, HunkId, RepoPath};
use jujuba_outline::Level;
use jujuba_repo::{ChangedFile, FileChange, Parent, Stack};
use jujuba_review::DescriptionHash;

use crate::{
    app::{App, DiffRequest, Effect, Selection, graph::Graph},
    commits::{CommitDetails, CommitModel, DiffError, DiffKey, DiffState, FileModel, FileStatus, Revision},
    content::{DiffShape, PreparedDiff, SizeLimits},
};

/// A stack, with what the app derives from it, such as the index of each commit and the diffs that its files wait
/// for. The models of its commits are in the stack's document.
pub struct StackModel {
    pub stack: Stack,

    /// The number of the stack, which grows with each new stack, and which the commit ranges of the stack keep.
    pub generation: u64,

    /// The index of each commit in the stack, by its change, which for a divergent change is the index of its
    /// oldest copy.
    pub indices: HashMap<ChangeId, usize>,

    /// The indices of the copies of each divergent change that the stack has several of, newest first.
    copies: HashMap<ChangeId, Vec<usize>>,

    /// The versions whose diffs a worker is preparing.
    pub requested: HashSet<DiffKey>,

    /// The commits whose files keep their full diffs, by their indices, in order.
    pub full_diff_commits: Vec<usize>,

    /// The commit whose files the workers diff first.
    selected_commit: Option<usize>,

    /// The graph of the stack pane.
    pub graph: Graph,

    /// Whether the stack pane shows rows for the base of the review range.
    pub shows_base: bool,

    /// Per-commit revision stamped once per reload, reused when a commit's ID, version, relative parent offsets, and
    /// file/copy metadata are unchanged so `app::coverage` checks range plans in O(1) without cloning commits.
    pub plan_revisions: Vec<Revision>,
}

impl StackModel {
    /// The index in the stack of the commit of `change`, unless it isn't in the stack.
    pub fn index_of(&self, change: &ChangeId) -> Option<usize> {
        self.indices.get(change).copied()
    }

    /// All indices in the stack of commits belonging to `change` (including every copy of a divergent change).
    pub fn indices_of(&self, change: &ChangeId) -> impl Iterator<Item = usize> + '_ {
        match self.copies.get(change) {
            Some(copies) => Either::Left(copies.iter().copied()),
            None => Either::Right(self.index_of(change).into_iter()),
        }
    }

    /// The index of the copy of the commit of `change` whose ID is `id`, where the stack has several copies of a
    /// divergent change, or else of the commit of `change`.
    pub fn copy_index(&self, change: &ChangeId, id: &CommitId) -> Option<usize> {
        let copies = self.copies.get(change).into_iter().flatten();

        copies
            .copied()
            .find(|&index| self.commit_id(index) == id)
            .or_else(|| self.index_of(change))
    }

    /// The index in `new`, the stack that replaces this one, of the commit at `index`: the same commit, or else
    /// the commit of its change. Of several copies of a divergent change, a rewritten copy takes the copy at its place
    /// among them, if `new` has as many copies.
    pub fn index_in(&self, new: &StackModel, index: usize) -> Option<usize> {
        let change = self.change(index);
        let Some(new_copies) = new.copies.get(change) else {
            return new.index_of(change);
        };

        let id = self.commit_id(index);
        let old_copies = self.copies.get(change).map_or(&[][..], Vec::as_slice);

        (new_copies.iter().copied())
            .find(|&copy| new.commit_id(copy) == id)
            .or_else(|| {
                let nth_copy = old_copies.iter().position(|&copy| copy == index)?;

                (old_copies.len() == new_copies.len()).then(|| new_copies[nth_copy])
            })
            .or_else(|| new.index_of(change))
    }

    /// The ID of the commit at `index`.
    ///
    /// # Panics
    ///
    /// If the stack has no commit at `index`.
    pub fn commit_id(&self, index: usize) -> &CommitId {
        &self.stack.commits()[index].metadata.commit_id
    }

    /// The change of the commit at `index`.
    ///
    /// # Panics
    ///
    /// If the stack has no commit at `index`.
    pub fn change(&self, index: usize) -> &ChangeId {
        &self.stack.commits()[index].metadata.change_id
    }
}

impl DiffKey {
    /// The versions that the diff of `change` compares.
    pub fn of(change: &FileChange) -> Self {
        Self {
            before: change.before().cloned(),
            after: change.after().cloned(),
        }
    }
}

impl App {
    /// Replaces the stack under review with `stack`. A commit that didn't change keeps its model, and with it its
    /// nodes in the tree and its layout. A file keeps the diff that the app has for its versions, and the app asks the
    /// workers for the others. Until a file's new diff arrives, it shows the diff that the previous stack showed.
    ///
    /// As the one place that installs a new [`Stack`], this enforces the review model of [`super`]. Derived state
    /// (progress, layouts, comment placement) is rebuilt from jj's current state together with the stored review data.
    /// Best-effort cursors such as the selection and search resolve their commit ranges again via
    /// [`CommitRange::carry`](super::CommitRange::carry). It also asks which changes jj rewrote into the stack, so
    /// marks and comments of squashed or rewritten changes carry over cleanly.
    pub fn set_stack(&mut self, stack: Stack) {
        let document = self.key_of(&self.selection);
        let mut old_models = mem::take(&mut self.stack_document.commits)
            .into_iter()
            .map(Some)
            .collect_vec();
        let mut old_stack = self.stack.take();
        let mut requested = old_stack
            .as_mut()
            .map(|old| mem::take(&mut old.requested))
            .unwrap_or_default();
        // The commits that the stack had, whose models are at the same indices, by their IDs and by their changes, so
        // that each copy of a divergent change finds its own model while its ID stays.
        let old_recorded = old_stack.as_ref().map_or(&[][..], |old| old.stack.commits());
        let old_plan = old_stack.as_ref().map_or(&[][..], |old| old.plan_revisions.as_slice());
        let old_by_id: HashMap<&CommitId, usize> = (0..)
            .zip(old_recorded)
            .map(|(index, commit)| (&commit.metadata.commit_id, index))
            .collect();
        let old_by_change: HashMap<&ChangeId, usize> = (0..)
            .zip(old_recorded)
            .map(|(index, commit)| (&commit.metadata.change_id, index))
            .collect();
        self.pulses.start_stack();

        let working_copy = stack.working_copy().map(|working_copy| working_copy.index);
        let mut requests = Vec::new();
        let mut full_diff_commits = Vec::new();
        let mut plan_revisions = Vec::with_capacity(stack.commits().len());
        let commits = stack
            .commits()
            .iter()
            .enumerate()
            .map(|(index, commit)| {
                let change = &commit.metadata.change_id;
                let old_index = (old_by_id.get(&commit.metadata.commit_id))
                    .or_else(|| old_by_change.get(change))
                    .copied();
                let old = old_index.and_then(|index| old_models[index].take());
                // A reused model can still hold old full diffs. Carry its index so we can evict it if the
                // selection moved away while the stack reloaded.
                if let Some(previous) = old_index.filter(|_| old.is_some())
                    && old_stack
                        .as_ref()
                        .is_some_and(|stack| stack.full_diff_commits.binary_search(&previous).is_ok())
                {
                    full_diff_commits.push(index);
                }

                let old_recorded = old_index.filter(|_| old.is_some()).map(|index| &*old_recorded[index]);
                let plan_revision = old_index
                    .zip(old_recorded)
                    .filter(|&(prev, old)| {
                        old.metadata.commit_id == commit.metadata.commit_id
                            && old.shows_same_version(commit)
                            && same_relative_parents(prev, &old.parents, index, &commit.parents)
                            && same_files(&old.files, &commit.files)
                    })
                    .map_or_else(Revision::next, |(prev, _)| old_plan[prev]);
                plan_revisions.push(plan_revision);
                // A commit that shows what it showed before keeps its version, which takes an encoding to make.
                let version = old
                    .as_ref()
                    .and_then(|old| old.details.version.clone())
                    .filter(|_| old_recorded.is_some_and(|old| old.shows_same_version(commit)))
                    .unwrap_or_else(|| jujuba_review::ReviewedVersion::new(commit.to_reviewed().encode().into_bytes()));
                let details = CommitDetails {
                    authored: commit.metadata.authored.as_ref().map(jiff::ZonedDateTime::timestamp),
                    change_id_prefix_len: commit.metadata.change_id_prefix_len,
                    is_working_copy: working_copy == Some(index),
                    version: Some(version),
                };
                // A rewrite of the commit pulses it, and its description and the files whose versions it changed. A
                // snapshot of the working copy keeps the commit's ID, so a changed file pulses the commit too.
                if let Some(old) = &old {
                    let mut changed =
                        old_recorded.is_some_and(|old| old.metadata.commit_id != commit.metadata.commit_id);
                    let description = DescriptionHash::of(&commit.metadata.description);
                    let old_description = old.description().map(|description| description.hash);

                    if old_description != Some(description) {
                        self.pulses.start_description(change.clone(), self.now.instant);
                        // A description that the user reviewed comes back unreviewed, since its mark is on its text,
                        // unless it is now empty, which leaves nothing to review.
                        if let Some(old_description) = old_description
                            && !commit.metadata.description.is_empty()
                            && self.marks.of(&old.change).is_some_and(|reviewed| {
                                reviewed.is_description_reviewed(old_description)
                                    && !reviewed.is_description_reviewed(description)
                            })
                        {
                            self.pulses.unreviewed.descriptions += 1;
                        }
                    }

                    for (index, file) in commit.files.iter().enumerate() {
                        let key = DiffKey::of(&file.change);
                        // Both lists are in path order, and most files keep their places.
                        let old_file = old.files().get(index).filter(|old| old.path == file.path).or_else(|| {
                            let index = old.files().binary_search_by(|old| old.path.cmp(&file.path)).ok()?;

                            old.files().get(index)
                        });

                        if old_file.is_none_or(|old| old.key != key) {
                            self.pulses
                                .start_file(change.clone(), file.path.clone(), self.now.instant);
                            changed = true;
                        }
                    }

                    if changed {
                        self.pulses.start_commit(change.clone(), self.now.instant);
                    }
                }

                let mut requests = DiffRequests {
                    commit: index,
                    requested: &mut requested,
                    new: &mut requests,
                };

                commit_model(old, commit, details, &mut requests, self.limits)
            })
            .collect_vec();

        // The copies of a change come in order, so `indices` keeps the oldest copy's index.
        let mut indices = HashMap::with_capacity(commits.len());
        let mut copies: HashMap<ChangeId, Vec<usize>> = HashMap::new();
        for (index, commit) in commits.iter().enumerate() {
            if let Some(newer) = indices.insert(commit.change.clone(), index) {
                copies
                    .entry(commit.change.clone())
                    .or_insert_with(|| vec![newer])
                    .push(index);
            }
        }

        self.stack_document.set_commits(commits);
        // The diffs that no file of the new stack waits for are dropped from the workers' queue. The full diffs of the
        // commits around the selected commit are asked for again for the commits of the new stack.
        let unneeded: HashSet<DiffKey> = requested
            .extract_if(|key| !self.stack_document.waits_for(key))
            .collect();

        if !unneeded.is_empty() {
            self.effects.push(Effect::ForgetDiffs(unneeded));
        }

        if !requests.is_empty() {
            self.effects.push(Effect::Diffs(requests));
        }

        let parents = stack
            .commits()
            .iter()
            .map(|commit| commit.parents.as_slice())
            .collect_vec();
        let shows_base = stack.range().base != jujuba_repo::Range::default().base;
        let base_len = if shows_base { stack.base().len() } else { 0 };
        let graph = Graph::new(&parents, base_len);
        self.generation += 1;
        self.stack = Some(StackModel {
            generation: self.generation,
            indices,
            copies,
            stack,
            requested,
            full_diff_commits,
            selected_commit: None,
            graph,
            shows_base,
            plan_revisions,
        });
        self.carry_ranges(old_stack.as_ref());
        self.list_documents_again(document);
        self.load_changes();
        self.find_rewrites();
        self.notify_unreviewed();
    }

    /// Gives the files with the versions of each of `diffs` the diff that a worker prepared. A file whose diff wasn't
    /// ready gets its shape, which changes its commit, and a file near the selected commit keeps the full diff for
    /// drawing.
    pub fn set_diffs(&mut self, diffs: Vec<(DiffKey, Result<Arc<PreparedDiff>, DiffError>)>) {
        if self.stack.is_none() {
            return;
        }

        let diffs = diffs
            .into_iter()
            .map(|(key, result)| (key, result.map_err(Arc::new)))
            .collect_vec();

        for (key, result) in &diffs {
            self.documents_diffed(key, result);
        }

        let Some(stack) = &mut self.stack else {
            return;
        };

        let mut commits_changed = false;
        for (key, result) in &diffs {
            stack.requested.remove(key);

            for (commit_index, file_index) in self.stack_document.take_waiting(key) {
                let commit = &mut self.stack_document.commits[commit_index];
                let change = commit.change.clone();
                let file = &mut commit.files_mut()[file_index];
                // The hunks that the new versions add to a file that showed a diff before pulse. If the file lost a
                // reviewed hunk, each new hunk that isn't reviewed counts as a hunk to review again, once the app knows
                // what reviews the stack's hunks.
                if let (DiffState::Outdated { shape: old, .. }, Ok(diff)) = (&file.diff, result) {
                    let reviewed = self.marks.of(&change);
                    let is_reviewed =
                        |hunk| reviewed.is_some_and(|reviewed| reviewed.is_hunk_reviewed(&file.path, hunk));
                    let old_hunks: HashSet<HunkId> = old.hunk_ids().collect();
                    let new_hunks: HashSet<HunkId> = diff.shape.hunk_ids().collect();
                    let lost_reviewed = old_hunks
                        .iter()
                        .any(|&hunk| is_reviewed(hunk) && !new_hunks.contains(&hunk));

                    for &hunk in new_hunks.difference(&old_hunks) {
                        self.pulses
                            .start_hunk(change.clone(), file.path.clone(), hunk, self.now.instant);

                        if lost_reviewed {
                            self.pulses.new_hunks.push((change.clone(), file.path.clone(), hunk));
                        }
                    }
                }

                file.diff = match result {
                    Ok(diff) => DiffState::Ready(diff.shape.clone()),
                    Err(error) => DiffState::Failed(error.clone()),
                };
                file.full = None;
                self.comments.commit_diffed(commit_index);
                commits_changed = true;
            }
        }

        if commits_changed {
            self.stack_document.invalidate();
        }

        // The files of the commits around the selected commit keep the full diffs for drawing. A commit of many files
        // gets the diffs of all of them at once, so each commit looks its files up in the batch once, rather than once
        // per diff.
        let full: HashMap<&DiffKey, &Arc<PreparedDiff>> = diffs
            .iter()
            .filter_map(|(key, result)| Some((key, result.as_ref().ok()?)))
            .collect();

        if !full.is_empty() {
            for &commit in &stack.full_diff_commits {
                self.stack_document.commits[commit].keep_full_diffs(&full);
            }
            self.full_diffs_revision = Revision::next();
        }

        self.notify_unreviewed();
    }

    /// Keeps the full diffs of the files of the commits around the selected commit, fetches those that are missing, and
    /// makes the workers diff the selected commit first.
    pub fn update_full_diffs(&mut self) {
        let commit_of = |node: jujuba_outline::Node<'_, jujuba_model::HunkId>| {
            node.ancestor(Level::Commit).map(|commit| commit.index_in_parent())
        };
        // The selected commit, also while a version of it shows, so that the stack's document shows its full diffs at
        // once when the version closes.
        let selected = self
            .selection
            .commits()
            .zip(self.stack.as_ref())
            .map(|(commits, stack)| commits.head_index(stack));
        // While a list is open, the commits of the items around its cursor, which the panes show next.
        let mut wanted = self.list_nodes_near_head(2).filter_map(commit_of).collect_vec();
        let count = self.stack_document.commits.len();
        let Some(stack) = &mut self.stack else {
            return;
        };

        // The selected commit and its neighbours, around the ends as j and k go. The root shows the first commit.
        let around = |commit: usize| [(commit + count - 1) % count, commit, (commit + 1) % count];
        wanted.extend(selected.or((count > 0).then_some(0)).into_iter().flat_map(around));
        wanted.sort_unstable();
        wanted.dedup();
        let first = selected.or_else(|| wanted.first().copied()).unwrap_or(0);
        let new_stack = stack.selected_commit.is_none();

        if stack.selected_commit != Some(first) {
            stack.selected_commit = Some(first);
            self.effects.push(Effect::DiffFirst(first));
        }

        if !new_stack && stack.full_diff_commits == wanted {
            return;
        }

        let mut dropped = false;
        for &index in &stack.full_diff_commits {
            if wanted.binary_search(&index).is_err() {
                self.stack_document.commits[index].drop_full_diffs();
                dropped = true;
            }
        }
        if dropped {
            self.full_diffs_revision = Revision::next();
        }

        let mut requests = Vec::new();
        for &index in &wanted {
            if !new_stack && stack.full_diff_commits.binary_search(&index).is_ok() {
                continue;
            }

            for file in self.stack_document.commits[index].files() {
                if file.full.is_none()
                    && matches!(file.diff, DiffState::Ready(_))
                    && stack.requested.insert(file.key.clone())
                {
                    requests.push(DiffRequest {
                        key: file.key.clone(),
                        path: file.path.clone(),
                        commit: index,
                    });
                }
            }
        }

        if !requests.is_empty() {
            self.effects.push(Effect::Diffs(requests));
        }

        stack.full_diff_commits = wanted;
    }

    /// Resolves the commit ranges of the selection and of the search in the new stack, which replaced `old`. A first
    /// stack with commits, or one after a stack without commits, selects its first commit.
    fn carry_ranges(&mut self, old: Option<&StackModel>) {
        let new = self.stack.as_ref().expect("the new stack is installed");
        self.selection = match &self.selection {
            Selection::Empty if !new.stack.commits().is_empty() => Selection::commit(new, 0),
            Selection::Empty => Selection::Empty,
            selection @ Selection::Commits(_) => {
                let commits = selection.commits().expect("a selection of commits has commits");

                match old.and_then(|old| commits.carry(old, new)) {
                    // The version and the parts inside stay while the range keeps its ends, and the trees find them
                    // again.
                    Some(carried) => {
                        let stays = carried.has_ends_of(commits);

                        Selection::new(
                            carried,
                            selection.entry().cloned().filter(|_| stays),
                            selection.inside().cloned().filter(|_| stays),
                            selection.depth(),
                        )
                    }
                    None => Selection::Empty,
                }
            }
        };

        if let Some(old) = old {
            self.carry_search_scope(old);
        }
    }
}

/// The models of `files`, given `old`, the models of the same commit or document before. A file keeps the diff that
/// `old` has for its versions, and the others show the diff that `old` shows for their paths until `requests` brings
/// their new ones.
pub fn file_models(
    old: &[FileModel],
    files: &[jujuba_repo::ChangedFile],
    requests: &mut DiffRequests<'_>,
) -> Vec<FileModel> {
    file_models_with_cache(old, iter::empty(), files, requests)
}

/// Like [`file_models`], also reusing ready diffs from `cached` (such as matching single-commit files in the stack
/// document) when the cached entry already has its full text diff or doesn't show text lines. Checking `cached` before
/// recording `requests` avoids queueing redundant diff jobs or leaking keys in `requests.requested`.
pub fn file_models_with_cache<'a>(
    old: &[FileModel],
    cached: impl IntoIterator<Item = &'a FileModel>,
    files: &[jujuba_repo::ChangedFile],
    requests: &mut DiffRequests<'_>,
) -> Vec<FileModel> {
    let mut ready: HashMap<&DiffKey, (Arc<DiffShape>, Option<Arc<PreparedDiff>>)> = HashMap::new();
    for file in cached {
        if let DiffState::Ready(shape) = &file.diff
            && (file.full.is_some() || !file.shows_text())
        {
            ready.insert(&file.key, (shape.clone(), file.full.clone()));
        }
    }

    let mut shown: HashMap<&RepoPath, Shown<'_>> = HashMap::new();
    for file in old {
        let (DiffState::Ready(shape) | DiffState::Outdated { shape, .. }) = &file.diff else {
            continue;
        };

        if matches!(file.diff, DiffState::Ready(_)) {
            ready.insert(&file.key, (shape.clone(), file.full.clone()));
        }

        shown.insert(&file.path, (shape.clone(), file.full.clone(), file.shown_key()));
    }

    files
        .iter()
        .map(|file| {
            let key = DiffKey::of(&file.change);
            let (diff, full) = match ready.get(&key) {
                Some((shape, full)) => (DiffState::Ready(shape.clone()), full.clone()),
                None => {
                    if requests.requested.insert(key.clone()) {
                        requests.new.push(DiffRequest {
                            key: key.clone(),
                            path: file.path.clone(),
                            commit: requests.commit,
                        });
                    }

                    match shown.get(&file.path) {
                        Some((shape, full, shown_key)) => (
                            DiffState::Outdated {
                                shape: shape.clone(),
                                key: (*shown_key).clone(),
                            },
                            full.clone(),
                        ),
                        None => (DiffState::Pending, None),
                    }
                }
            };
            FileModel {
                path: file.path.clone(),
                status: match file.change {
                    FileChange::Added { .. } => FileStatus::Added,
                    FileChange::Deleted { .. } => FileStatus::Deleted,
                    FileChange::Modified { .. } => FileStatus::Modified,
                },
                key,
                diff,
                full,
                copy_source: file.source.clone(),
            }
        })
        .collect()
}

/// The diffs that a new stack, or a document whose files a worker listed, asks the workers for.
pub struct DiffRequests<'a> {
    /// The index of the commit whose files ask.
    pub commit: usize,

    /// The versions whose diffs a worker is preparing, which aren't asked for again.
    pub requested: &'a mut HashSet<DiffKey>,

    pub new: &'a mut Vec<DiffRequest>,
}

/// The diff that a file of the previous stack showed, the full diff that it kept, and their versions.
type Shown<'a> = (Arc<DiffShape>, Option<Arc<PreparedDiff>>, &'a DiffKey);

/// The model of `commit`, given `old`, the model of its change in the previous stack, if it had one. A commit with the
/// same description, details and file versions keeps the old model. Otherwise its files keep the diffs that the old
/// model has for their versions, and the others show the old model's diffs until `requests` brings their new ones.
fn commit_model(
    mut old: Option<CommitModel>,
    commit: &jujuba_repo::Commit,
    details: CommitDetails,
    requests: &mut DiffRequests<'_>,
    limits: SizeLimits,
) -> CommitModel {
    let metadata = &commit.metadata;
    if let Some(old) = old.take_if(|old| {
        old.description()
            .is_some_and(|description| *description.text == metadata.description)
            && old.details == details
            && has_same_files(old.files(), &commit.files)
    }) {
        return old;
    }

    let files = file_models(old.as_ref().map_or(&[][..], |old| old.files()), &commit.files, requests);

    CommitModel::new(
        metadata.change_id.clone(),
        &metadata.description,
        details,
        files,
        limits,
    )
}

/// Whether `old`, the models of the files of the commit in the previous stack, are of `files`: the same paths, with the
/// same versions and sources.
fn has_same_files(old: &[FileModel], files: &[jujuba_repo::ChangedFile]) -> bool {
    old.len() == files.len()
        && old.iter().zip(files).all(|(file, new)| {
            file.path == new.path
                && file.copy_source == new.source
                && file.key.before.as_ref() == new.change.before()
                && file.key.after.as_ref() == new.change.after()
        })
}

/// Whether two `Arc<[ChangedFile]>` lists represent the same paths, versions, and copy/rename sources, with an O(1)
/// pointer fast path when `Stack` kept the previous slice unchanged.
fn same_files(old: &Arc<[ChangedFile]>, new: &Arc<[ChangedFile]>) -> bool {
    Arc::ptr_eq(old, new)
        || (old.len() == new.len()
            && old.iter().zip(new.iter()).all(|(a, b)| {
                a.path == b.path
                    && a.source == b.source
                    && a.change.before() == b.change.before()
                    && a.change.after() == b.change.after()
            }))
}

/// Whether two commits at `old_index` and `new_index` have identical parent edges relative to their own indices, so
/// adding or removing unrelated commits above a range does not invalidate its coverage plan.
fn same_relative_parents(old_index: usize, old: &[Parent], new_index: usize, new: &[Parent]) -> bool {
    old.len() == new.len()
        && old.iter().zip(new).all(|(a, b)| match (*a, *b) {
            (Parent::Stack(pa), Parent::Stack(pb)) => {
                pa.checked_sub(old_index) == pb.checked_sub(new_index)
                    && old_index.checked_sub(pa) == new_index.checked_sub(pb)
            }
            (a, b) => a == b,
        })
}
