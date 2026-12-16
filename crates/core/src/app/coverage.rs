//! Files of individual commits that count as reviewed because the user reviewed every hunk of a combined diff across a
//! group of changes currently in the stack, as [`jujuba_review::CoveredGroup`] describes.
//!
//! Like [`super::folds`], coverage is derived fresh from the current stack and stored combined marks, and never stored
//! itself: if a later commit in the group is abandoned or rewritten, or an intervening commit modifies the file,
//! coverage automatically stops holding and the remaining commits become unreviewed again.

use std::{
    collections::{HashMap, HashSet},
    mem,
    ops::RangeInclusive,
    sync::{Arc, Weak},
};

use itertools::Itertools as _;
use jujuba_model::{ChangeId, RepoPath};
use jujuba_repo::Stack;
use jujuba_review::{ChangeGroup, CoveredGroup, CoveredTarget};

use crate::{
    app::{App, DocumentKey, Effect, Loading, StoreState},
    commits::{CombinedMarkKey, CommitModel, DiffState, Revision},
};

/// Active and pending coverage entries for stored combined marks in the current stack, keyed by [`ChangeGroup`] so each
/// group computes and stores its [`CoveragePlanKey`] once across all of its files.
#[derive(Default)]
pub(crate) struct Coverage {
    groups: HashMap<ChangeGroup, GroupCoverage>,

    /// Number of files across `groups` currently in [`CoverageState::Pending`], keeping
    /// [`is_pending`](Self::is_pending) O(1).
    pending_count: usize,

    /// `(generation, combined_keys_revision)` that `groups` was last reconciled against.
    reconciled_stack: Option<(u64, Revision)>,

    /// `documents.revision()` that pending entries were last checked against.
    reconciled_docs: Option<Revision>,
}

impl Coverage {
    /// Whether any stored combined mark in the current stack is still waiting for a worker to resolve its combined or
    /// per-commit hunks.
    pub(crate) fn is_pending(&self) -> bool {
        self.pending_count > 0
    }

    fn count_pending(state: &CoverageState) -> usize {
        usize::from(matches!(state, CoverageState::Pending { .. }))
    }

    fn set_file_state(
        pending_count: &mut usize,
        group: &mut GroupCoverage,
        path: RepoPath,
        next: CoverageState,
    ) -> Option<CoverageState> {
        let added = Self::count_pending(&next);
        *pending_count += added;
        group.pending += added;

        let old = group.files.insert(path, next);

        if let Some(old) = &old {
            let removed = Self::count_pending(old);
            *pending_count -= removed;
            group.pending -= removed;
        }

        old
    }
}

/// Coverage entries for every active combined-marked file belonging to one [`ChangeGroup`].
struct GroupCoverage {
    key: Arc<CoveragePlanKey>,
    files: HashMap<RepoPath, CoverageState>,

    /// Number of files in `files` currently [`CoverageState::Pending`], so document updates skip resolved groups.
    pending: usize,
}

/// Identifies the commits, versions, topology, and file/copy metadata in a group's span `first..=last` via the
/// per-commit [`Revision`]s stamped once per reload in [`StackModel::plan_revisions`](super::stack::StackModel), so
/// steady-state reloads check unchanged ranges with zero allocations or commit clones.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CoveragePlanKey(Box<[Revision]>);

impl CoveragePlanKey {
    fn of(revisions: &[Revision]) -> Self {
        Self(revisions.into())
    }

    fn revisions(&self) -> &[Revision] {
        &self.0
    }
}

enum CoverageState {
    /// A worker is resolving this entry; dropping `_waiting` cancels its `Weak` token.
    Pending { _waiting: Arc<()> },

    /// Resolution finished (`Marks::covered` owns any active [`CoveredGroup`]).
    Resolved,
}

/// A request for a worker to resolve the combined and per-commit hunk IDs of stored combined marks in `stack`.
#[derive(Debug)]
pub(crate) struct CoverageRequest {
    pub(crate) stack: Stack,
    pub(crate) items: Vec<CoverageItem>,
}

/// One stored `(group, path)` combined mark to resolve against `stack`.
#[derive(Debug)]
pub(crate) struct CoverageItem {
    pub(crate) group: ChangeGroup,
    pub(crate) path: RepoPath,
    pub(crate) key: Arc<CoveragePlanKey>,
    pub(crate) range: RangeInclusive<usize>,
    pub(crate) waited_for: Weak<()>,
}

/// The resolved [`CoveredGroup`] of a [`CoverageItem`], or `None` if it does not cover the current stack.
#[derive(Debug)]
pub struct FoundCoverage {
    pub(crate) group: ChangeGroup,
    pub(crate) path: RepoPath,
    pub(crate) key: Arc<CoveragePlanKey>,
    pub(crate) covered: Option<CoveredGroup>,
}

impl App {
    /// Reconciles active [`CoveredGroup`]s with the current stack and stored combined marks.
    ///
    /// Queries only stored groups whose canonical lead change is currently in the stack (O(N log M) rather than
    /// scanning repo history), resolves synchronously whenever an already-listed combined document holds the ready
    /// combined and per-commit [`DiffShape`](crate::content::DiffShape)s, and asks a worker for the rest.
    pub(super) fn update_coverage(&mut self) {
        if self.store == StoreState::Opening {
            return;
        }

        let Some(stack) = &self.stack else {
            return;
        };

        let stack_stamp = (self.generation, self.combined_keys_revision);
        let docs_rev = self.documents.revision();

        if self.coverage.reconciled_stack == Some(stack_stamp) {
            if self.coverage.pending_count == 0 || self.coverage.reconciled_docs == Some(docs_rev) {
                return;
            }

            self.coverage.reconciled_docs = Some(docs_rev);
            self.resolve_pending_coverage_from_documents();

            return;
        }

        self.coverage.reconciled_stack = Some(stack_stamp);
        self.coverage.reconciled_docs = Some(docs_rev);

        // Find every stored combined group whose changes are all currently present in `stack`, querying only groups
        // whose canonical first change (`group.changes()[0]`) is in `stack.indices`.
        let mut active: Vec<(ChangeGroup, RangeInclusive<usize>, Vec<RepoPath>)> = Vec::new();

        for lead in stack.indices.keys() {
            for (group, paths) in self.marks.combined_groups_with_lead(lead) {
                let mut min_index = usize::MAX;
                let mut max_index = 0;
                let mut all_present = true;

                for change in group.changes() {
                    let mut found = false;

                    for index in stack.indices_of(change) {
                        min_index = min_index.min(index);
                        max_index = max_index.max(index);
                        found = true;
                    }

                    if !found {
                        all_present = false;
                        break;
                    }
                }

                if all_present && min_index <= max_index {
                    active.push((group.clone(), min_index..=max_index, paths.cloned().collect_vec()));
                }
            }
        }

        let mut dirty_changes: HashSet<ChangeId> = HashSet::new();

        // Remove groups that are no longer active in `stack`.
        if !self.coverage.groups.is_empty() {
            let active_groups: HashSet<&ChangeGroup> = active.iter().map(|(group, _, _)| group).collect();
            let Coverage {
                groups, pending_count, ..
            } = &mut self.coverage;

            for (group, group_coverage) in groups.extract_if(|group, _| !active_groups.contains(group)) {
                *pending_count -= group_coverage.pending;

                for (path, state) in group_coverage.files {
                    if matches!(state, CoverageState::Resolved) {
                        dirty_changes.extend(self.marks.covered_changes_of(&group, &path).cloned());
                        self.marks.remove_covered(&group, &path);
                    }
                }
            }
        }

        let mut plan_keys: HashMap<(usize, usize), Arc<CoveragePlanKey>> = HashMap::new();
        let mut requests = Vec::new();

        for (group, range, paths) in active {
            let range_revisions = &self.stack.as_ref().expect("checked above").plan_revisions[range.clone()];

            // If this group already exists with a different plan key, tear down its old entries first.
            if self
                .coverage
                .groups
                .get(&group)
                .is_some_and(|existing| existing.key.revisions() != range_revisions)
                && let Some(old) = self.coverage.groups.remove(&group)
            {
                self.coverage.pending_count -= old.pending;

                for (path, state) in old.files {
                    if matches!(state, CoverageState::Resolved) {
                        dirty_changes.extend(self.marks.covered_changes_of(&group, &path).cloned());
                        self.marks.remove_covered(&group, &path);
                    }
                }
            }

            // Remove any files within this group whose combined marks were emptied.
            if let Some(existing) = self.coverage.groups.get_mut(&group) {
                let active_paths: HashSet<&RepoPath> = paths.iter().collect();

                for (path, state) in existing.files.extract_if(|path, _| !active_paths.contains(path)) {
                    let pending = Coverage::count_pending(&state);
                    existing.pending -= pending;
                    self.coverage.pending_count -= pending;

                    if matches!(state, CoverageState::Resolved) {
                        dirty_changes.extend(self.marks.covered_changes_of(&group, &path).cloned());
                        self.marks.remove_covered(&group, &path);
                    }
                }
            }

            let mut range_key: Option<Arc<CoveragePlanKey>> = None;
            let range_bounds = (*range.start(), *range.end());

            for path in paths {
                let existing_state = self
                    .coverage
                    .groups
                    .get(&group)
                    .and_then(|existing| existing.files.get(&path));

                if matches!(existing_state, Some(CoverageState::Resolved)) {
                    continue;
                }

                let already_pending = matches!(existing_state, Some(CoverageState::Pending { .. }));

                if let Some(covered) = self.ready_combined_coverage(&group, &path) {
                    let key = range_key.get_or_insert_with(|| {
                        let revisions = &self.stack.as_ref().expect("checked above").plan_revisions[range.clone()];

                        plan_keys
                            .entry(range_bounds)
                            .or_insert_with(|| Arc::new(CoveragePlanKey::of(revisions)))
                            .clone()
                    });

                    dirty_changes.extend(covered.targets.iter().map(|target| target.change.clone()));
                    self.marks.upsert_covered(covered);

                    let group_entry = self
                        .coverage
                        .groups
                        .entry(group.clone())
                        .or_insert_with(|| GroupCoverage {
                            key: key.clone(),
                            files: HashMap::new(),
                            pending: 0,
                        });
                    Coverage::set_file_state(
                        &mut self.coverage.pending_count,
                        group_entry,
                        path,
                        CoverageState::Resolved,
                    );

                    continue;
                }

                if already_pending {
                    continue;
                }

                let key = range_key.get_or_insert_with(|| {
                    let revisions = &self.stack.as_ref().expect("checked above").plan_revisions[range.clone()];

                    plan_keys
                        .entry(range_bounds)
                        .or_insert_with(|| Arc::new(CoveragePlanKey::of(revisions)))
                        .clone()
                });
                let waiting = Arc::new(());

                requests.push(CoverageItem {
                    group: group.clone(),
                    path: path.clone(),
                    key: key.clone(),
                    range: range.clone(),
                    waited_for: Arc::downgrade(&waiting),
                });

                let group_entry = self
                    .coverage
                    .groups
                    .entry(group.clone())
                    .or_insert_with(|| GroupCoverage {
                        key: key.clone(),
                        files: HashMap::new(),
                        pending: 0,
                    });
                Coverage::set_file_state(
                    &mut self.coverage.pending_count,
                    group_entry,
                    path,
                    CoverageState::Pending { _waiting: waiting },
                );
            }
        }

        if !dirty_changes.is_empty() {
            self.marks_changed_in(dirty_changes);
        }

        if !requests.is_empty() {
            let stack = self.stack.as_ref().expect("checked above").stack.clone();

            self.effects.push(Effect::FindCoverage(Box::new(CoverageRequest {
                stack,
                items: requests,
            })));
        }
    }

    /// Resolves any currently pending coverage entries whose combined and per-commit diffs are now ready in
    /// `self.documents`, skipping groups with no pending files.
    fn resolve_pending_coverage_from_documents(&mut self) {
        let mut resolved: Vec<(ChangeGroup, RepoPath, CoveredGroup)> = Vec::new();

        for (group, group_coverage) in &self.coverage.groups {
            if group_coverage.pending == 0 {
                continue;
            }

            for (path, state) in &group_coverage.files {
                if matches!(state, CoverageState::Pending { .. })
                    && let Some(covered) = self.ready_combined_coverage(group, path)
                {
                    resolved.push((group.clone(), path.clone(), covered));
                }
            }
        }

        if resolved.is_empty() {
            return;
        }

        let mut dirty_changes: HashSet<ChangeId> = HashSet::new();

        for (group, path, covered) in resolved {
            dirty_changes.extend(covered.targets.iter().map(|target| target.change.clone()));
            self.marks.upsert_covered(covered);

            if let Some(group_entry) = self.coverage.groups.get_mut(&group) {
                Coverage::set_file_state(
                    &mut self.coverage.pending_count,
                    group_entry,
                    path,
                    CoverageState::Resolved,
                );
            }
        }

        if !dirty_changes.is_empty() {
            self.marks_changed_in(dirty_changes);
        }
    }

    /// Takes the resolved [`CoveredGroup`]s from a worker, installs those whose plan key still matches, and refreshes
    /// progress and lists.
    pub(super) fn coverage_found(&mut self, found: Vec<FoundCoverage>) {
        let mut changed = false;
        let mut dirty_changes: HashSet<ChangeId> = HashSet::new();

        for FoundCoverage {
            group,
            path,
            key,
            covered,
        } in found
        {
            let Some(group_entry) = self.coverage.groups.get_mut(&group) else {
                continue;
            };

            if group_entry.key != key {
                continue;
            }

            let Some(slot) = group_entry.files.get_mut(&path) else {
                continue;
            };

            let old = mem::replace(slot, CoverageState::Resolved);
            let removed_pending = Coverage::count_pending(&old);
            group_entry.pending -= removed_pending;
            self.coverage.pending_count -= removed_pending;

            dirty_changes.extend(self.marks.covered_changes_of(&group, &path).cloned());

            match covered {
                Some(covered) => {
                    dirty_changes.extend(covered.targets.iter().map(|target| target.change.clone()));
                    self.marks.upsert_covered(covered);
                }
                None => {
                    self.marks.remove_covered(&group, &path);
                }
            }

            changed = true;
        }

        if changed {
            self.marks_changed_in(dirty_changes);
            self.refresh();
        }

        self.notify_unreviewed();
    }

    /// Builds a [`CoveredGroup`] synchronously if an already-listed combined document in `self.documents` holds
    /// `(group, path)` with ready diffs for both the combined file and every target commit file.
    fn ready_combined_coverage(&self, group: &ChangeGroup, path: &RepoPath) -> Option<CoveredGroup> {
        let commits = &self.stack_document.commits;

        for listed in self.documents.listed() {
            let (DocumentKey::Combined(range), Loading::Listed) = (&listed.key, &listed.loading) else {
                continue;
            };
            let Some(model) = listed.document.commits.first() else {
                continue;
            };
            let Some((file_index, file)) = model.file(path) else {
                continue;
            };
            let Some(combined_file) = model.combined_files().and_then(|files| files.get(file_index)) else {
                continue;
            };

            if !matches!(combined_file.mark_key.as_ref(), Some(CombinedMarkKey::Group(g)) if g == group) {
                continue;
            }

            let DiffState::Ready(shape) = &file.diff else {
                continue;
            };

            let targets = combined_file
                .commit_files
                .iter()
                .map(|commit_file| target_from_ready(commits, range.first + commit_file.commit, &commit_file.path))
                .collect::<Option<Vec<_>>>()?;

            return Some(CoveredGroup {
                group: group.clone(),
                path: path.clone(),
                hunks: shape.hunk_ids().collect(),
                targets,
            });
        }

        None
    }
}

/// Builds a [`CoveredTarget`] from `commits[index]` at `path` if its diff is already [`DiffState::Ready`].
fn target_from_ready(commits: &[CommitModel], index: usize, path: &RepoPath) -> Option<CoveredTarget> {
    let commit = commits.get(index)?;
    let (_, file) = commit.file(path)?;
    let DiffState::Ready(shape) = &file.diff else {
        return None;
    };

    Some(CoveredTarget {
        change: commit.change.clone(),
        path: path.clone(),
        hunks: shape.hunk_ids().collect(),
    })
}
