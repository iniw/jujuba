use std::{
    collections::{HashMap, HashSet},
    fmt,
    hash::{BuildHasherDefault, Hasher},
    iter,
};

use derive_more::{Add, AsRef, From, Into, Sub, Sum};
use jujuba_model::{ChangeId, HunkId, RepoPath};
use xxhash_rust::xxh3::{Xxh3, xxh3_64_with_seed, xxh3_128};

use carry::{Carried, CarriedFiles};
pub use carry::{CarriedFile, FoldStep};
pub use combined::{ChangeGroup, CombinedFileSelection, CombinedMarks, CombinedUnmarking, CoveredGroup, CoveredTarget};
use combined::{CombinedMarksBuilder, CombinedSets, Covered, CoveredGroups, CoveredPaths};

mod carry;
mod combined;
#[cfg(test)]
mod tests;

/// The marks that the user set in the changes whose marks the app loaded, and the version of each change that the user
/// last reviewed.
///
/// Marks belong to content: a rewrite that changes a hunk gives it a new [`HunkId`], so the new hunk starts
/// unreviewed. The marks of hunks that no longer exist stay, but count for nothing, because the reviewed state is only
/// computed for the hunks that the caller passes in.
///
/// A change whose marks aren't loaded has no reviewed state at all, rather than an empty one, so that the app can't
/// show it as unreviewed, or take a mark on it that the loaded marks would then overwrite.
///
/// The marks of a change that jj rewrote into another, as `jj squash` does, count for the change that it went into, so
/// that its reviewed hunks stay reviewed there as long as they are unchanged. A file whose hunks the fold combined
/// counts as reviewed through the steps that made it, as [`CarriedFile`] describes. Symmetrically, combined marks on a
/// [`ChangeGroup`] cover the individual commits' files through [`CoveredGroup`] while those commits still compose into
/// that combined diff in the stack, and carry onto a single commit when all changes of the group are squashed into it.
#[derive(Clone, Debug, Default)]
pub struct Marks {
    changes: HashMap<ChangeId, MarkSets, foldhash::fast::RandomState>,

    /// The changes that jj rewrote into each change, whose marks count for it too.
    rewritten: HashMap<ChangeId, Vec<ChangeId>, foldhash::fast::RandomState>,

    /// Marks on hunks of combined diffs keyed by [`ChangeGroup`].
    combined: CombinedSets,

    /// For each change, the combined groups whose changes are all the change itself or rewritten into it.
    rewritten_groups: HashMap<ChangeId, Vec<ChangeGroup>, foldhash::fast::RandomState>,

    /// Reverse of `rewritten_groups`: for each combined group, the changes that every change of the group was
    /// rewritten into.
    group_rewritten_into: HashMap<ChangeGroup, Vec<ChangeId>, foldhash::fast::RandomState>,

    /// The carried files of each change, by path.
    carried: HashMap<ChangeId, CarriedFiles, foldhash::fast::RandomState>,

    /// For each change, the changes whose carried files have a step in it, whose reviewed state its marks change.
    carriers: HashMap<ChangeId, HashSet<ChangeId>, foldhash::fast::RandomState>,

    /// Active covered groups in the current stack, keyed by `(group, path)`.
    covered: CoveredGroups,

    /// Reverse index from each covered target `(change, path)` to the `(group, path)` keys in `covered`.
    covered_by_target: HashMap<ChangeId, CoveredPaths, foldhash::fast::RandomState>,
}

impl Marks {
    /// What the user reviewed in `change` — including marks from changes and combined groups that jj rewrote into it,
    /// carried files, and covered groups — or `None` if its marks aren't loaded.
    pub fn of(&self, change: &ChangeId) -> Option<ReviewedInChange<'_>> {
        let (change, own) = self.changes.get_key_value(change)?;

        Some(ReviewedInChange {
            change: Some(change),
            own,
            rewritten: self.rewritten.get(change).map_or(&[], Vec::as_slice),
            rewritten_groups: self.rewritten_groups.get(change).map_or(&[], Vec::as_slice),
            carried: self.carried.get(change),
            covered: self.covered_by_target.get(change),
            marks: self,
        })
    }

    /// The marks that `change` holds itself, without those of the changes that jj rewrote into it and without its
    /// carried or covered files, or `None` if its marks aren't loaded.
    pub fn marked_in(&self, change: &ChangeId) -> Option<ReviewedInChange<'_>> {
        Some(ReviewedInChange {
            change: None,
            own: self.changes.get(change)?,
            rewritten: &[],
            rewritten_groups: &[],
            carried: None,
            covered: None,
            marks: self,
        })
    }

    /// Makes the marks of other changes count for the changes that jj rewrote them into. `rewritten` holds each change
    /// with the changes that were rewritten into it, and replaces what the call before set. The marks of a rewritten
    /// change that aren't loaded yet count for nothing until they are.
    pub fn set_rewritten(&mut self, rewritten: impl IntoIterator<Item = (ChangeId, Vec<ChangeId>)>) {
        self.rewritten = rewritten
            .into_iter()
            .map(|(carrier, mut sources)| {
                sources.sort_unstable();
                sources.dedup();

                (carrier, sources)
            })
            .collect();

        self.rebuild_rewritten_groups();
    }

    /// Makes the hunks of `files`, files of `change`, count as reviewed while the user reviewed their steps, and
    /// replaces the carried files that the call before set for `change`. The marks of a step's change that aren't
    /// loaded review nothing until they are.
    pub fn set_carried(&mut self, change: ChangeId, files: Vec<CarriedFile>) {
        if let Some(old) = self.carried.remove(&change) {
            for step in old.values().flat_map(|carried| FoldStep::all(&carried.steps)) {
                if let Some(carriers) = self.carriers.get_mut(&step.change) {
                    carriers.remove(&change);

                    if carriers.is_empty() {
                        self.carriers.remove(&step.change);
                    }
                }
            }
        }

        if files.is_empty() {
            return;
        }

        let mut carried = CarriedFiles::default();
        for CarriedFile { path, hunks, steps } in files {
            for step in FoldStep::all(&steps) {
                self.carriers
                    .entry(step.change.clone())
                    .or_default()
                    .insert(change.clone());
            }

            let mut file = Carried {
                hunks: hunks.into_iter().collect(),
                steps,
                holds: false,
            };
            file.update(&path, &self.changes);
            carried.insert(path, file);
        }

        self.carried.insert(change, carried);
    }

    /// The changes whose carried files have a step in `change`, whose reviewed state changes with the marks of
    /// `change`.
    pub fn carriers_of(&self, change: &ChangeId) -> impl Iterator<Item = &ChangeId> {
        self.carriers.get(change).into_iter().flatten()
    }

    /// Replaces the active [`CoveredGroup`]s for the current stack. Each group's files count as reviewed in their
    /// individual commits while every hunk of the group's combined diff is marked in its combined marks.
    pub fn set_covered(&mut self, groups: Vec<CoveredGroup>) {
        self.covered.clear();
        self.covered_by_target.clear();

        for group in groups {
            self.upsert_covered(group);
        }
    }

    /// Inserts or replaces the active [`CoveredGroup`] for `(group.group, group.path)`.
    pub fn upsert_covered(&mut self, group: CoveredGroup) {
        self.remove_covered(&group.group, &group.path);

        let entry = Covered::new(&group.group, &group.path, group.hunks, group.targets, &self.combined);
        let key = (group.group.clone(), group.path.clone());

        for (change, by_path) in &entry.targets {
            let target_paths = self.covered_by_target.entry(change.clone()).or_default();
            for path in by_path.keys() {
                target_paths.entry(path.clone()).or_default().push(key.clone());
            }
        }

        self.covered.entry(group.group).or_default().insert(group.path, entry);
    }

    /// Removes the active [`CoveredGroup`] for `(group, path)`, if present, returning whether one was removed.
    pub fn remove_covered(&mut self, group: &ChangeGroup, path: &RepoPath) -> bool {
        let Some(files) = self.covered.get_mut(group) else {
            return false;
        };
        let Some(entry) = files.remove(path) else {
            return false;
        };

        if files.is_empty() {
            self.covered.remove(group);
        }

        for (change, by_path) in &entry.targets {
            let Some(target_paths) = self.covered_by_target.get_mut(change) else {
                continue;
            };

            for target_path in by_path.keys() {
                if let Some(keys) = target_paths.get_mut(target_path) {
                    keys.retain(|(g, p)| g != group || p != path);

                    if keys.is_empty() {
                        target_paths.remove(target_path);
                    }
                }
            }

            if target_paths.is_empty() {
                self.covered_by_target.remove(change);
            }
        }

        true
    }

    /// The changes whose reviewed state depends on the combined marks of `(group, path)`: every target of an active
    /// [`CoveredGroup`] for `(group, path)`, plus any change into which all changes of `group` were rewritten.
    pub fn covered_changes_of<'a>(
        &'a self,
        group: &ChangeGroup,
        path: &RepoPath,
    ) -> impl Iterator<Item = &'a ChangeId> {
        let covered = self
            .covered
            .get(group)
            .and_then(|files| files.get(path))
            .into_iter()
            .flat_map(|entry| entry.targets.keys());
        let rewritten = self.group_rewritten_into.get(group).into_iter().flatten();

        covered.chain(rewritten)
    }

    /// A lookup view of the directly marked hunks of `path` in the combined diff of `group`, so callers checking many
    /// hunks of one file look `(group, path)` up once.
    pub fn combined_file_marks<'a>(&'a self, group: &ChangeGroup, path: &RepoPath) -> CombinedFileMarks<'a> {
        CombinedFileMarks(self.combined.get(group).and_then(|files| files.get(path)))
    }

    /// Whether the hunk `hunk` of `path` in the combined diff of `group` is directly marked.
    pub fn is_combined_hunk_reviewed(&self, group: &ChangeGroup, path: &RepoPath, hunk: HunkId) -> bool {
        self.combined_file_marks(group, path).contains(hunk)
    }

    /// Every [`ChangeGroup`] whose canonical first change (`group.changes()[0]`) is `lead` and that currently holds
    /// combined marks, paired with an iterator of its marked paths. Runs in O(log M + k) rather than scanning all
    /// stored combined marks.
    pub fn combined_groups_with_lead<'a>(
        &'a self,
        lead: &'a ChangeId,
    ) -> impl Iterator<Item = (&'a ChangeGroup, impl Iterator<Item = &'a RepoPath> + 'a)> + 'a {
        let start = ChangeGroup::singleton(lead.clone());

        self.combined
            .range(start..)
            .take_while(move |(group, _)| group.changes().first() == Some(lead))
            .filter(|(_, files)| !files.is_empty())
            .map(|(group, files)| {
                (
                    group,
                    files
                        .iter()
                        .filter(|(_, hunks)| !hunks.is_empty())
                        .map(|(path, _)| path),
                )
            })
    }

    /// Loads combined marks read from the store, merging them with any marks already in memory.
    pub fn load_combined(&mut self, marks: Vec<CombinedMarks>) {
        self.insert_combined(&marks);
    }

    /// Sets combined hunk marks for groups of changes, returning whether any new `(group, path)` key was added.
    pub fn insert_combined<'a>(&mut self, marks: impl IntoIterator<Item = &'a CombinedMarks>) -> bool {
        let mut keys_changed = false;

        for group_marks in marks {
            if group_marks.is_empty() {
                continue;
            }

            let is_new_group = !self.combined.contains_key(&group_marks.group);
            let files = self.combined.entry(group_marks.group.clone()).or_default();

            for file in &group_marks.files {
                if file.hunks.is_empty() {
                    continue;
                }

                let hunks = files.entry(file.path.clone()).or_default();
                let was_empty = hunks.is_empty();
                hunks.extend(&file.hunks);

                if was_empty && !hunks.is_empty() {
                    keys_changed = true;
                }
            }

            if is_new_group && !self.rewritten.is_empty() {
                self.link_rewritten_group(&group_marks.group);
            }

            self.update_covered(&group_marks.group, &group_marks.files);
        }

        keys_changed
    }

    /// Removes combined hunk marks for groups of changes, returning whether any `(group, path)` key became empty and
    /// was removed.
    pub fn remove_combined(&mut self, marks: &[CombinedMarks]) -> bool {
        let mut keys_changed = false;

        for group_marks in marks {
            let Some(files) = self.combined.get_mut(&group_marks.group) else {
                continue;
            };

            for file in &group_marks.files {
                let Some(hunks) = files.get_mut(&file.path) else {
                    continue;
                };

                for hunk in &file.hunks {
                    hunks.remove(hunk);
                }

                if hunks.is_empty() {
                    files.remove(&file.path);
                    keys_changed = true;
                }
            }

            if files.is_empty() {
                self.combined.remove(&group_marks.group);
                self.unlink_rewritten_group(&group_marks.group);
            }

            self.update_covered(&group_marks.group, &group_marks.files);
        }

        keys_changed
    }

    /// The missing combined marks for `targets`, or `None` if any referenced change's marks aren't loaded yet.
    ///
    /// A target whose constituent commits are all already reviewed (and whose diffs were all ready) contributes no
    /// missing combined marks.
    pub fn missing_combined(&self, targets: &[CombinedFileSelection]) -> Option<Vec<CombinedMarks>> {
        let mut missing = CombinedMarksBuilder::default();

        for target in targets {
            for change in target.group.changes() {
                self.of(change)?;
            }

            let mut all_commits_reviewed = target.all_commit_diffs_ready && !target.commit_marks.is_empty();
            for commit_marks in &target.commit_marks {
                let reviewed = self.of(&commit_marks.change)?;

                if all_commits_reviewed
                    && !commit_marks
                        .files
                        .iter()
                        .all(|file| reviewed.are_all_hunks_reviewed(&file.path, file.hunks.iter().copied()))
                {
                    all_commits_reviewed = false;
                }
            }

            if !all_commits_reviewed {
                let direct = self.combined_file_marks(&target.group, &target.path);

                missing.push(
                    &target.group,
                    &target.path,
                    target.selected.iter().copied().filter(|&hunk| !direct.contains(hunk)),
                );
            }
        }

        Some(missing.finish())
    }

    /// What unmarking `marks`, marks of one change, takes. It removes the marks of `marks` that are set, each in the
    /// change or combined group that holds it: the change itself, a change that jj rewrote into it, or a combined
    /// group whose changes were rewritten into it. A carried or covered file with hunks among `marks` loses the marks
    /// that make it count as reviewed, and its other hunks get marks of their own in the change, so that they stay
    /// reviewed.
    pub fn unmarking(&self, marks: &ChangeMarks) -> Unmarking {
        let mut removed = ChangeMarksBuilder::from_change_marks(self.marks_set_by_change(marks));
        let mut removed_combined = CombinedMarksBuilder::default();

        // Combined marks from groups whose changes were all rewritten into `marks.change`.
        if let Some(groups) = self.rewritten_groups.get(&marks.change) {
            for group in groups {
                let Some(files) = self.combined.get(group) else {
                    continue;
                };

                for file in &marks.files {
                    let Some(marked) = files.get(&file.path) else {
                        continue;
                    };

                    removed_combined.push(
                        group,
                        &file.path,
                        file.hunks.iter().copied().filter(|hunk| marked.contains(hunk)),
                    );
                }
            }
        }

        // Carried files (from squash folds) whose hunks overlap `marks`.
        let carried = marks.files.iter().filter_map(|file| {
            let carried = self.carried.get(&marks.change)?.get(&file.path)?;
            let unmarks = carried.holds && file.hunks.iter().any(|hunk| carried.hunks.contains(hunk));

            unmarks.then_some((file, carried))
        });

        let mut preserved_sets: Vec<(&FileMarks, &HashSet<HunkId, PrehashedState>)> = Vec::new();
        for (file, carried) in carried {
            for step in FoldStep::all(&carried.steps) {
                if step.is_marked(&file.path, &self.changes) {
                    removed.push(&step.change, &file.path, step.hunks.iter().copied());
                }
            }

            preserved_sets.push((file, &carried.hunks));
        }

        // Active covered groups whose target on `(marks.change, file.path)` overlaps `marks`.
        if let Some(by_path) = self.covered_by_target.get(&marks.change) {
            for file in &marks.files {
                let Some(keys) = by_path.get(&file.path) else {
                    continue;
                };

                for (group, covered_path) in keys {
                    let Some(covered) = self.covered.get(group).and_then(|files| files.get(covered_path)) else {
                        continue;
                    };
                    let Some(target_hunks) = covered.target(&marks.change, &file.path) else {
                        continue;
                    };

                    if covered.holds && file.hunks.iter().any(|hunk| target_hunks.contains(hunk)) {
                        removed_combined.push(group, covered_path, covered.hunks.iter().copied());
                        preserved_sets.push((file, target_hunks));
                    }
                }
            }
        }

        let removed = removed.finish();
        let removed_combined = removed_combined.finish();

        // The hunks of broken carried or covered files that `marks` leaves, which stay reviewed if an unremoved mark
        // still holds them, and else need a mark of their own.
        let kept = if preserved_sets.is_empty() {
            ChangeMarks {
                change: marks.change.clone(),
                description_hash: None,
                files: Vec::new(),
            }
        } else {
            let removed_set: HashSet<(&ChangeId, &RepoPath, HunkId), foldhash::fast::RandomState> = removed
                .iter()
                .flat_map(|cm| {
                    cm.files
                        .iter()
                        .flat_map(move |file| file.hunks.iter().map(move |&hunk| (&cm.change, &file.path, hunk)))
                })
                .collect();
            let removed_combined_set: HashSet<(&ChangeGroup, &RepoPath, HunkId), foldhash::fast::RandomState> =
                removed_combined
                    .iter()
                    .flat_map(|cm| {
                        cm.files
                            .iter()
                            .flat_map(move |file| file.hunks.iter().map(move |&hunk| (&cm.group, &file.path, hunk)))
                    })
                    .collect();
            let unmarked_by_path: HashMap<&RepoPath, HashSet<HunkId, PrehashedState>, foldhash::fast::RandomState> =
                marks
                    .files
                    .iter()
                    .map(|file| (&file.path, file.hunks.iter().copied().collect()))
                    .collect();

            let holders = iter::once(&marks.change).chain(self.rewritten.get(&marks.change).into_iter().flatten());
            let rewritten_groups = self.rewritten_groups.get(&marks.change).map_or(&[][..], Vec::as_slice);
            let is_kept_marked = |path: &RepoPath, hunk: HunkId| {
                let in_change = holders.clone().any(|holder| {
                    self.changes
                        .get(holder)
                        .and_then(|sets| sets.hunks.get(path))
                        .is_some_and(|hunks| hunks.contains(&hunk))
                        && !removed_set.contains(&(holder, path, hunk))
                });
                let in_rewritten_group = rewritten_groups.iter().any(|group| {
                    self.is_combined_hunk_reviewed(group, path, hunk)
                        && !removed_combined_set.contains(&(group, path, hunk))
                });

                in_change || in_rewritten_group
            };

            let mut kept_by_path: HashMap<&RepoPath, Vec<HunkId>, foldhash::fast::RandomState> = HashMap::default();
            for (file, hunks) in preserved_sets {
                let unmarked = &unmarked_by_path[&file.path];
                let entry = kept_by_path.entry(&file.path).or_default();

                for &hunk in hunks {
                    if !unmarked.contains(&hunk) && !is_kept_marked(&file.path, hunk) {
                        entry.push(hunk);
                    }
                }
            }

            ChangeMarks {
                change: marks.change.clone(),
                description_hash: None,
                files: marks
                    .files
                    .iter()
                    .filter_map(|file| {
                        let mut hunks = kept_by_path.remove(&file.path)?;
                        hunks.sort_unstable();
                        hunks.dedup();

                        (!hunks.is_empty()).then(|| FileMarks {
                            path: file.path.clone(),
                            hunks,
                        })
                    })
                    .collect(),
            }
        };

        Unmarking {
            removed,
            removed_combined,
            kept,
        }
    }

    /// What unmarking `targets`, selected combined files, takes.
    pub fn unmarking_combined(&self, targets: &[CombinedFileSelection]) -> CombinedUnmarking {
        let mut removed = ChangeMarksBuilder::default();
        let mut removed_combined = CombinedMarksBuilder::default();
        let mut kept = ChangeMarksBuilder::default();
        let mut kept_combined = CombinedMarksBuilder::default();

        for target in targets {
            let direct = self.combined_file_marks(&target.group, &target.path);
            removed_combined.push(
                &target.group,
                &target.path,
                target.selected.iter().copied().filter(|&hunk| direct.contains(hunk)),
            );

            // If the constituent commits independently review the file even without coverage from `(group, path)`,
            // remove their individual marks and preserve any unselected sibling combined hunks as direct combined
            // marks.
            let commits_reviewed_independently = target.all_commit_diffs_ready
                && !target.commit_marks.is_empty()
                && target.commit_marks.iter().all(|cm| {
                    self.of(&cm.change).is_some_and(|reviewed| {
                        cm.files.iter().all(|file| {
                            reviewed.are_all_hunks_reviewed_excluding(
                                &file.path,
                                file.hunks.iter().copied(),
                                Some((&target.group, &target.path)),
                            )
                        })
                    })
                });

            if commits_reviewed_independently {
                for cm in &target.commit_marks {
                    let unmarking = self.unmarking(cm);
                    removed.extend(unmarking.removed);
                    removed_combined.extend(unmarking.removed_combined);

                    if !unmarking.kept.is_empty() {
                        kept.extend(iter::once(unmarking.kept));
                    }
                }

                let selected_set: HashSet<HunkId, PrehashedState> = target.selected.iter().copied().collect();
                let removed_for_this: HashSet<HunkId, PrehashedState> = removed_combined
                    .hunks_for(&target.group, &target.path)
                    .iter()
                    .copied()
                    .collect();

                kept_combined.push(
                    &target.group,
                    &target.path,
                    target.all_hunks.iter().copied().filter(|hunk| {
                        !selected_set.contains(hunk) && (!direct.contains(*hunk) || removed_for_this.contains(hunk))
                    }),
                );
            }
        }

        let removed = removed.finish();

        CombinedUnmarking {
            kept: kept.finish_excluding(&removed),
            removed,
            removed_combined: removed_combined.finish(),
            kept_combined: kept_combined.finish(),
        }
    }

    /// Adds the marks that the store holds for `changes`, which are loaded afterwards: `marks`, the marks of some of
    /// them, and `versions`, the versions of some of them that the user last reviewed. A change that was loaded
    /// already keeps the marks that it has, because they include the user's changes since the store read them.
    pub fn load(
        &mut self,
        changes: impl IntoIterator<Item = ChangeId>,
        marks: Vec<ChangeMarks>,
        versions: impl IntoIterator<Item = (ChangeId, ReviewedVersion)>,
    ) {
        let new: HashSet<ChangeId> = changes
            .into_iter()
            .filter(|change| !self.changes.contains_key(change))
            .collect();

        for change in &new {
            self.changes.insert(change.clone(), MarkSets::default());
        }

        self.insert(marks.iter().filter(|marks| new.contains(&marks.change)));

        for (change, version) in versions {
            if new.contains(&change) {
                self.set_reviewed_version(&change, Some(version));
            }
        }

        // A carried file with a step in a change that loaded now may count as reviewed now.
        for carrier in new.iter().flat_map(|change| self.carriers.get(change)).flatten() {
            if let Some(files) = self.carried.get_mut(carrier) {
                for (path, file) in files {
                    file.update(path, &self.changes);
                }
            }
        }
    }

    /// Sets `marks`. The marks of a change that isn't loaded are left out, because the marks that load later replace
    /// them.
    pub fn insert<'a>(&mut self, marks: impl IntoIterator<Item = &'a ChangeMarks>) {
        for change in marks {
            let Some(sets) = self.changes.get_mut(&change.change) else {
                debug_assert!(false, "the marks of {:?} aren't loaded", change.change);
                continue;
            };
            sets.descriptions.extend(change.description_hash);

            for file in &change.files {
                sets.hunks.entry(file.path.clone()).or_default().extend(&file.hunks);
            }

            self.update_carried(&change.change, &change.files);
        }
    }

    /// Removes the marks of the descriptions and the hunks of `marks`, which may be set or not, and leaves the versions
    /// that the user reviewed.
    pub fn remove(&mut self, marks: &[ChangeMarks]) {
        for change in marks {
            let Some(sets) = self.changes.get_mut(&change.change) else {
                continue;
            };
            if let Some(hash) = change.description_hash {
                sets.descriptions.remove(&hash);
            }

            for file in &change.files {
                if let Some(hunks) = sets.hunks.get_mut(&file.path) {
                    for hunk in &file.hunks {
                        hunks.remove(hunk);
                    }
                }
            }

            self.update_carried(&change.change, &change.files);
        }
    }

    /// Makes `version` the version of `change` that the user last reviewed, or forgets that version when `version` is
    /// `None`, for example to take back the version that a mark set. Leaves a change that isn't loaded alone, as
    /// [`insert`](Self::insert) does.
    pub fn set_reviewed_version(&mut self, change: &ChangeId, version: Option<ReviewedVersion>) {
        match self.changes.get_mut(change) {
            Some(sets) => sets.reviewed_version = version,
            None => debug_assert!(false, "the marks of {change:?} aren't loaded"),
        }
    }

    /// The marks of `marks`, marks of one change, that are set, each in the change that holds it: the change itself,
    /// or a change that jj rewrote into it.
    fn marks_set_by_change<'a>(&'a self, marks: &'a ChangeMarks) -> impl Iterator<Item = ChangeMarks> + 'a {
        iter::once(&marks.change)
            .chain(self.rewritten.get(&marks.change).into_iter().flatten())
            .filter_map(|change| {
                let set = self.marked_in(change)?.filter(
                    ChangeMarks {
                        change: change.clone(),
                        ..marks.clone()
                    },
                    true,
                );

                (!set.is_empty()).then_some(set)
            })
    }

    /// Updates whether the carried files at the paths of `files` count as reviewed, after the marks of `change` at
    /// those paths changed.
    fn update_carried(&mut self, change: &ChangeId, files: &[FileMarks]) {
        let Some(carriers) = self.carriers.get(change) else {
            return;
        };
        for carrier in carriers {
            let Some(carried) = self.carried.get_mut(carrier) else {
                continue;
            };
            for file in files {
                if let Some(carried) = carried.get_mut(&file.path) {
                    carried.update(&file.path, &self.changes);
                }
            }
        }
    }

    /// Updates whether active covered groups for `group` at the paths of `files` hold after `group`'s combined marks
    /// changed.
    fn update_covered(&mut self, group: &ChangeGroup, files: &[FileMarks]) {
        let Some(by_path) = self.covered.get_mut(group) else {
            return;
        };

        for file in files {
            if let Some(entry) = by_path.get_mut(&file.path) {
                entry.update(group, &file.path, &self.combined);
            }
        }
    }

    /// Links `group` into `rewritten_groups` and `group_rewritten_into` for any carrier whose rewritten set covers it.
    fn link_rewritten_group(&mut self, group: &ChangeGroup) {
        let group_len = group.changes().len();

        for (carrier, sources) in &self.rewritten {
            if group_len <= sources.len() + 1
                && group
                    .changes()
                    .iter()
                    .all(|change| change == carrier || sources.binary_search(change).is_ok())
            {
                self.rewritten_groups
                    .entry(carrier.clone())
                    .or_default()
                    .push(group.clone());
                self.group_rewritten_into
                    .entry(group.clone())
                    .or_default()
                    .push(carrier.clone());
            }
        }
    }

    /// Removes `group` from `rewritten_groups` and `group_rewritten_into`.
    fn unlink_rewritten_group(&mut self, group: &ChangeGroup) {
        let Some(carriers) = self.group_rewritten_into.remove(group) else {
            return;
        };

        for carrier in carriers {
            if let Some(groups) = self.rewritten_groups.get_mut(&carrier) {
                groups.retain(|existing| existing != group);

                if groups.is_empty() {
                    self.rewritten_groups.remove(&carrier);
                }
            }
        }
    }

    /// Recomputes which combined groups have all their changes rewritten into each commit of `rewritten`.
    ///
    /// Queries `self.combined` by each candidate lead change (`{carrier} ∪ sources`) in O(log M) instead of scanning
    /// every stored combined group.
    fn rebuild_rewritten_groups(&mut self) {
        self.rewritten_groups.clear();
        self.group_rewritten_into.clear();

        if self.rewritten.is_empty() || self.combined.is_empty() {
            return;
        }

        for (carrier, sources) in &self.rewritten {
            let max_len = sources.len() + 1;
            let leads = iter::once(carrier)
                .filter(|c| sources.binary_search(c).is_err())
                .chain(sources.iter());

            for lead in leads {
                let start = ChangeGroup::singleton(lead.clone());

                for (group, files) in self
                    .combined
                    .range(start..)
                    .take_while(|(group, _)| group.changes().first() == Some(lead))
                {
                    if files.is_empty() || group.changes().len() > max_len {
                        continue;
                    }

                    if group
                        .changes()
                        .iter()
                        .all(|change| change == carrier || sources.binary_search(change).is_ok())
                    {
                        self.rewritten_groups
                            .entry(carrier.clone())
                            .or_default()
                            .push(group.clone());
                        self.group_rewritten_into
                            .entry(group.clone())
                            .or_default()
                            .push(carrier.clone());
                    }
                }
            }
        }
    }
}

/// Directly marked hunks of one file in one combined [`ChangeGroup`], returned by [`Marks::combined_file_marks`] so
/// callers checking many hunks look `(group, path)` up once.
#[derive(Clone, Copy, Debug)]
pub struct CombinedFileMarks<'a>(Option<&'a HashSet<HunkId, PrehashedState>>);

impl CombinedFileMarks<'_> {
    /// Whether `hunk` is directly marked in this combined file.
    pub fn contains(self, hunk: HunkId) -> bool {
        self.0.is_some_and(|hunks| hunks.contains(&hunk))
    }
}

/// What [`Marks::unmarking`] takes to unmark marks of a change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unmarking {
    /// The per-commit marks to remove, each in the change that holds it.
    pub removed: Vec<ChangeMarks>,

    /// The combined marks to remove, each in the group that holds it.
    pub removed_combined: Vec<CombinedMarks>,

    /// The marks to set in the change once those of `removed` and `removed_combined` are gone, which may be empty.
    pub kept: ChangeMarks,
}

/// What the user reviewed in one change whose marks are loaded, and in the changes that jj rewrote into it: a view into
/// [`Marks`] that looks the change up once.
#[derive(Clone, Copy, Debug)]
pub struct ReviewedInChange<'a> {
    /// The change being queried, or `None` when viewing only the change's own direct marks (`marked_in`).
    change: Option<&'a ChangeId>,

    own: &'a MarkSets,

    /// The changes that jj rewrote into the change.
    rewritten: &'a [ChangeId],

    /// Combined groups whose changes were all rewritten into the change.
    rewritten_groups: &'a [ChangeGroup],

    carried: Option<&'a CarriedFiles>,

    covered: Option<&'a CoveredPaths>,

    marks: &'a Marks,
}

impl<'a> ReviewedInChange<'a> {
    /// The version of the change that the user last marked something in.
    pub fn reviewed_version(self) -> Option<&'a ReviewedVersion> {
        self.own.reviewed_version.as_ref()
    }

    /// Whether the user reviewed the version of the description whose hash is `description_hash`.
    pub fn is_description_reviewed(self, description_hash: DescriptionHash) -> bool {
        self.sets().any(|sets| sets.descriptions.contains(&description_hash))
    }

    /// Whether the user reviewed the hunk `hunk` of the file at `path`.
    pub fn is_hunk_reviewed(self, path: &RepoPath, hunk: HunkId) -> bool {
        self.is_hunk_reviewed_excluding(path, hunk, None)
    }

    /// Whether the user reviewed every hunk in `hunks` of the file at `path`.
    pub fn are_all_hunks_reviewed(self, path: &RepoPath, hunks: impl IntoIterator<Item = HunkId>) -> bool {
        self.are_all_hunks_reviewed_excluding(path, hunks, None)
    }

    /// Whether the user reviewed `hunk` of `path`, optionally ignoring coverage from `excluded`.
    fn is_hunk_reviewed_excluding(
        self,
        path: &RepoPath,
        hunk: HunkId,
        excluded: Option<(&ChangeGroup, &RepoPath)>,
    ) -> bool {
        self.sets()
            .any(|sets| sets.hunks.get(path).is_some_and(|reviewed| reviewed.contains(&hunk)))
            || self
                .rewritten_groups
                .iter()
                .any(|group| self.marks.is_combined_hunk_reviewed(group, path, hunk))
            || self.carried(path).is_some_and(|carried| carried.contains(&hunk))
            || self.is_covered_excluding(path, hunk, excluded)
    }

    /// Whether the user reviewed every hunk in `hunks` of `path`, resolving all applicable hunk sets once per file.
    fn are_all_hunks_reviewed_excluding(
        self,
        path: &RepoPath,
        hunks: impl IntoIterator<Item = HunkId>,
        excluded: Option<(&ChangeGroup, &RepoPath)>,
    ) -> bool {
        if self.rewritten.is_empty()
            && self.rewritten_groups.is_empty()
            && self.carried(path).is_none()
            && !self.has_covered(path)
        {
            let Some(reviewed) = self.own.hunks.get(path) else {
                return hunks.into_iter().next().is_none();
            };

            return hunks.into_iter().all(|hunk| reviewed.contains(&hunk));
        }

        let sets = self.file_hunk_sets(path, excluded);
        if sets.is_empty() {
            return hunks.into_iter().next().is_none();
        }

        hunks.into_iter().all(|hunk| sets.iter().any(|set| set.contains(&hunk)))
    }

    /// The marks of `marks`, marks of this change, that are set if `set`, or else those that aren't.
    pub fn filter(self, mut marks: ChangeMarks, set: bool) -> ChangeMarks {
        marks.description_hash = marks
            .description_hash
            .filter(|&hash| self.is_description_reviewed(hash) == set);

        marks.files.retain_mut(|file| {
            if self.rewritten.is_empty()
                && self.rewritten_groups.is_empty()
                && self.carried(&file.path).is_none()
                && !self.has_covered(&file.path)
            {
                let reviewed = self.own.hunks.get(&file.path);
                file.hunks
                    .retain(|hunk| reviewed.is_some_and(|reviewed| reviewed.contains(hunk)) == set);
            } else {
                let sets = self.file_hunk_sets(&file.path, None);
                file.hunks.retain(|hunk| sets.iter().any(|s| s.contains(hunk)) == set);
            }

            !file.hunks.is_empty()
        });

        marks
    }

    /// The progress of the description, which counts as one hunk, so that the app can add it to the progress of the
    /// files to get the progress of the commit.
    pub fn description_progress(self, description_hash: DescriptionHash) -> Progress {
        Progress::of_hunk(self.is_description_reviewed(description_hash))
    }

    /// How many of `hunks`, the hunks of the file at `path` in the current diff, the user reviewed, or an unknown
    /// progress when `hunks` is `None`, because the app hasn't computed the file's diff yet. Every changed file has at
    /// least one hunk, if need be from [`whole_file_hunk`].
    pub fn file_progress(self, path: &RepoPath, hunks: Option<impl IntoIterator<Item = HunkId>>) -> Progress {
        let Some(hunks) = hunks else {
            return Progress::unknown();
        };

        // The hunks of a file of a change that nothing was rewritten into, and that isn't carried or covered, are
        // looked up in one set.
        if self.rewritten.is_empty()
            && self.rewritten_groups.is_empty()
            && self.carried(path).is_none()
            && !self.has_covered(path)
        {
            let reviewed = self.own.hunks.get(path);
            return hunks
                .into_iter()
                .map(|hunk| Progress::of_hunk(reviewed.is_some_and(|reviewed| reviewed.contains(&hunk))))
                .sum();
        }

        let sets = self.file_hunk_sets(path, None);
        hunks
            .into_iter()
            .map(|hunk| Progress::of_hunk(sets.iter().any(|set| set.contains(&hunk))))
            .sum()
    }

    /// Resolves every active set of reviewed hunks for `path` once, avoiding per-hunk map lookups when checking all
    /// hunks of a carried, covered, or rewritten file.
    fn file_hunk_sets(
        self,
        path: &RepoPath,
        excluded: Option<(&ChangeGroup, &RepoPath)>,
    ) -> Vec<&'a HashSet<HunkId, PrehashedState>> {
        let mut out = Vec::new();

        for sets in self.sets() {
            if let Some(hunks) = sets.hunks.get(path) {
                out.push(hunks);
            }
        }

        for group in self.rewritten_groups {
            if let Some(hunks) = self.marks.combined.get(group).and_then(|files| files.get(path)) {
                out.push(hunks);
            }
        }

        if let Some(carried) = self.carried(path) {
            out.push(carried);
        }

        if let (Some(change), Some(keys)) = (self.change, self.covered.and_then(|files| files.get(path))) {
            for (group, covered_path) in keys {
                if excluded.is_some_and(|(ex_group, ex_path)| group == ex_group && covered_path == ex_path) {
                    continue;
                }

                if let Some(covered) = self.marks.covered.get(group).and_then(|files| files.get(covered_path))
                    && covered.holds
                    && let Some(hunks) = covered.target(change, path)
                {
                    out.push(hunks);
                }
            }
        }

        out
    }

    /// The hunks of the carried file at `path` while they count as reviewed.
    fn carried(self, path: &RepoPath) -> Option<&'a HashSet<HunkId, PrehashedState>> {
        let carried = self.carried?.get(path)?;

        carried.holds.then_some(&carried.hunks)
    }

    fn has_covered(self, path: &RepoPath) -> bool {
        self.covered.and_then(|files| files.get(path)).is_some_and(|keys| {
            keys.iter().any(|(group, covered_path)| {
                self.marks
                    .covered
                    .get(group)
                    .and_then(|files| files.get(covered_path))
                    .is_some_and(|covered| covered.holds)
            })
        })
    }

    fn is_covered_excluding(self, path: &RepoPath, hunk: HunkId, excluded: Option<(&ChangeGroup, &RepoPath)>) -> bool {
        let (Some(change), Some(keys)) = (self.change, self.covered.and_then(|files| files.get(path))) else {
            return false;
        };

        keys.iter().any(|(group, covered_path)| {
            if excluded.is_some_and(|(ex_group, ex_path)| group == ex_group && covered_path == ex_path) {
                return false;
            }

            self.marks
                .covered
                .get(group)
                .and_then(|files| files.get(covered_path))
                .is_some_and(|covered| {
                    covered.holds && covered.target(change, path).is_some_and(|hunks| hunks.contains(&hunk))
                })
        })
    }

    /// The marks of the change, then those of the loaded changes that jj rewrote into it.
    fn sets(self) -> impl Iterator<Item = &'a MarkSets> {
        iter::once(self.own).chain(
            self.rewritten
                .iter()
                .filter_map(|change| self.marks.changes.get(change)),
        )
    }
}

/// A version of a change that the user reviewed, encoded by the app, such as the trees that the user saw, which outlast
/// the change's commit and also cover a version that was never a commit, such as a snapshot of the working copy.
#[derive(Clone, Debug, PartialEq, Eq, AsRef)]
#[as_ref([u8])]
pub struct ReviewedVersion(Box<[u8]>);

impl ReviewedVersion {
    /// Wraps `bytes`, which identify a version of a change as the app chooses. Any bytes are valid, because only the
    /// app knows what they mean.
    pub fn new(bytes: impl Into<Box<[u8]>>) -> Self {
        Self(bytes.into())
    }
}

/// The hash of a commit's whole description, which identifies the version of the description that the user reviewed.
///
/// Any 128-bit value converts into it, because whether a value is the hash of a description can't be checked without
/// the description.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, From, Into)]
pub struct DescriptionHash(u128);

impl DescriptionHash {
    /// Hashes `description` with xxh3-128 over its UTF-8 bytes. The store keeps the hash, so this must stay the same
    /// across versions of jujuba.
    pub fn of(description: &str) -> Self {
        Self(xxh3_128(description.as_bytes()))
    }
}

/// Marks of one change: on a version of its description, and on hunks of its files.
///
/// They are grouped by change and file, so that [`Marks`] and the store look each change and each path up once, rather
/// than once per hunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeMarks {
    pub change: ChangeId,

    /// The hash of the version of the description that the mark is on, if any.
    pub description_hash: Option<DescriptionHash>,

    pub files: Vec<FileMarks>,
}

impl ChangeMarks {
    /// Whether there is no mark, neither of the description nor of a hunk.
    pub fn is_empty(&self) -> bool {
        self.description_hash.is_none() && self.files.iter().all(|file| file.hunks.is_empty())
    }
}

/// Marks on hunks of one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileMarks {
    pub path: RepoPath,
    pub hunks: Vec<HunkId>,
}

/// How many of a set of hunks the user reviewed. It displays as `3/12`, or as `3/?` when the hunks of some file, or the
/// marks of some change, are unknown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Add, Sub, Sum)]
pub struct Progress {
    reviewed: usize,
    total: usize,

    /// The number of files or changes whose reviewed state the app doesn't know.
    unknown: usize,
}

impl Progress {
    /// A known progress of `reviewed` out of `total` hunks.
    ///
    /// # Panics
    ///
    /// If `reviewed > total`.
    pub fn known(reviewed: usize, total: usize) -> Self {
        assert!(
            reviewed <= total,
            "reviewed ({reviewed}) must not exceed total ({total})"
        );

        Self {
            reviewed,
            total,
            unknown: 0,
        }
    }

    /// The progress of one hunk, which the user reviewed or not, such as a hunk whose reviewed state the caller
    /// computes from the marks of several changes.
    pub fn of_hunk(reviewed: bool) -> Self {
        Self {
            reviewed: usize::from(reviewed),
            total: 1,
            unknown: 0,
        }
    }

    /// The progress of something whose reviewed state isn't known yet, such as a file whose diff the app hasn't
    /// computed, or a change whose marks it hasn't loaded.
    pub fn unknown() -> Self {
        Self {
            reviewed: 0,
            total: 0,
            unknown: 1,
        }
    }

    /// The number of reviewed hunks.
    pub fn reviewed(self) -> usize {
        self.reviewed
    }

    /// The number of hunks.
    pub fn total(self) -> usize {
        self.total
    }

    /// Whether the progress knows the hunks of every file and the marks of every change that it counts.
    pub fn is_known(self) -> bool {
        self.unknown == 0
    }

    /// Whether the user reviewed every hunk and the progress [is known](Self::is_known). So a commit with a file whose
    /// diff the app hasn't computed yet never counts as reviewed, and one with nothing to review does.
    pub fn is_complete(self) -> bool {
        self.is_known() && self.reviewed == self.total
    }
}

impl fmt::Display for Progress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_known() {
            write!(f, "{}/{}", self.reviewed, self.total)
        } else {
            write!(f, "{}/?", self.reviewed)
        }
    }
}

/// The ID of the one hunk of a changed file that has no text hunks, such as a binary file, an empty file or a change of
/// mode only, so that the user can mark the whole file as reviewed.
///
/// `old` and `new` identify the file's versions before and after the change, or are `None` where the file doesn't
/// exist. They must cover everything that a change can change, not only the content: the caller encodes the content ID
/// together with the file's type and mode, such as whether it is executable or a symlink, so that a change of mode
/// gets an ID of its own. The ID is the 128-bit XXH3 hash, with the default secret and seed, of these bytes, in this
/// order:
///
/// 1. The byte `0xff`.
/// 2. For `old` and then `new`: the byte `0` for `None`, or the byte `1`, the length of the bytes as a little-endian
///    `u64`, and the bytes.
///
/// So it only equals the ID of a text hunk, or of another change, if XXH3-128 collides. Review marks keep the IDs on
/// disk, so these bytes must not change.
pub fn whole_file_hunk(old: Option<&[u8]>, new: Option<&[u8]>) -> HunkId {
    let mut hasher = Xxh3::new();
    hasher.update(&[0xff]);

    for version in [old, new] {
        match version {
            None => hasher.update(&[0]),
            Some(version) => {
                hasher.update(&[1]);
                hasher.update(&(version.len() as u64).to_le_bytes());
                hasher.update(version);
            }
        }
    }

    hasher.digest128()
}

/// The ID for a change of the executable bit to `executable` alongside text hunks. The file's content can change
/// independently, so the ID hashes only the new bit, prefixed with `0xfe` to distinguish it from other hunk IDs.
/// The store keeps hunk IDs, so these bytes must stay the same.
pub fn file_mode_hunk(executable: bool) -> HunkId {
    xxh3_128(&[0xfe, u8::from(executable)])
}

/// The ID for the single hunk of a file whose changes cancel out across a multi-commit selection (`before == after`).
/// Prefixed with `0xfd` to distinguish it from text, whole-file (`0xff`), and file-mode (`0xfe`) hunk IDs. The store
/// keeps hunk IDs, so this byte must stay the same.
pub fn no_net_change_hunk() -> HunkId {
    xxh3_128(&[0xfd])
}

/// The marks of one change, as [`Marks`] holds them.
#[derive(Clone, Debug, Default)]
struct MarkSets {
    /// The version of the change that the user last marked something in.
    reviewed_version: Option<ReviewedVersion>,

    descriptions: HashSet<DescriptionHash, PrehashedState>,
    hunks: HashMap<RepoPath, HashSet<HunkId, PrehashedState>, foldhash::fast::RandomState>,
}

/// Builds the hashers of the sets of hunk IDs and description hashes, which are xxh3 hashes already, so hashing them
/// again would only cost time.
type PrehashedState = BuildHasherDefault<PrehashedHasher>;

/// A hasher that keeps the low 64 bits of a `u128` hash as the hash.
#[derive(Default)]
struct PrehashedHasher(u64);

impl Hasher for PrehashedHasher {
    fn write_u128(&mut self, hash: u128) {
        self.0 = hash as u64;
    }

    // `HunkId` and `DescriptionHash` derive `Hash`, which writes their `u128`, so this only runs if that changes.
    fn write(&mut self, bytes: &[u8]) {
        self.0 = xxh3_64_with_seed(bytes, self.0);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

/// Accumulates per-change file hunk marks indexed by `(change, path)` in O(1) per file, avoiding O(F^2) scans over
/// `Vec<FileMarks>`.
#[derive(Default)]
pub struct ChangeMarksBuilder {
    changes: Vec<ChangeMarks>,
    change_indices: HashMap<ChangeId, usize, foldhash::fast::RandomState>,
    file_indices: Vec<HashMap<RepoPath, usize, foldhash::fast::RandomState>>,
}

impl ChangeMarksBuilder {
    fn from_change_marks(initial: impl IntoIterator<Item = ChangeMarks>) -> Self {
        let mut builder = Self::default();

        for cm in initial {
            let index = builder.changes.len();
            let mut files_map = HashMap::default();

            for (file_index, file) in cm.files.iter().enumerate() {
                files_map.insert(file.path.clone(), file_index);
            }

            builder.change_indices.insert(cm.change.clone(), index);
            builder.file_indices.push(files_map);
            builder.changes.push(cm);
        }

        builder
    }

    /// Adds `hunks` for `(change, path)`, deduplicating hunks.
    pub fn push(&mut self, change: &ChangeId, path: &RepoPath, hunks: impl IntoIterator<Item = HunkId>) {
        let mut hunks = hunks.into_iter();
        let Some(first) = hunks.next() else {
            return;
        };

        let change_index = match self.change_indices.get(change) {
            Some(&index) => index,
            None => {
                let index = self.changes.len();
                self.changes.push(ChangeMarks {
                    change: change.clone(),
                    description_hash: None,
                    files: Vec::new(),
                });
                self.change_indices.insert(change.clone(), index);
                self.file_indices.push(HashMap::default());

                index
            }
        };

        let files = &mut self.changes[change_index].files;
        let file_index = match self.file_indices[change_index].get(path) {
            Some(&index) => index,
            None => {
                let index = files.len();
                files.push(FileMarks {
                    path: path.clone(),
                    hunks: Vec::new(),
                });
                self.file_indices[change_index].insert(path.clone(), index);

                index
            }
        };

        extend_hunks(&mut files[file_index].hunks, first, hunks);
    }

    /// Merges all file marks from `marks` into this builder.
    pub fn extend(&mut self, marks: impl IntoIterator<Item = ChangeMarks>) {
        for cm in marks {
            for file in cm.files {
                self.push(&cm.change, &file.path, file.hunks);
            }
        }
    }

    /// Returns the accumulated per-change marks in insertion order.
    pub fn finish(self) -> Vec<ChangeMarks> {
        self.changes
    }

    /// Returns the accumulated per-change marks with any hunks present in `excluded` removed.
    pub fn finish_excluding(mut self, excluded: &[ChangeMarks]) -> Vec<ChangeMarks> {
        for ex in excluded {
            let Some(&change_index) = self.change_indices.get(&ex.change) else {
                continue;
            };

            for ex_file in &ex.files {
                let Some(&file_index) = self.file_indices[change_index].get(&ex_file.path) else {
                    continue;
                };

                let target = &mut self.changes[change_index].files[file_index].hunks;

                if ex_file.hunks.len() > 16 {
                    let set: HashSet<HunkId, PrehashedState> = ex_file.hunks.iter().copied().collect();
                    target.retain(|hunk| !set.contains(hunk));
                } else {
                    target.retain(|hunk| !ex_file.hunks.contains(hunk));
                }
            }
        }

        for cm in &mut self.changes {
            cm.files.retain(|file| !file.hunks.is_empty());
        }

        self.changes.retain(|cm| !cm.is_empty());

        self.changes
    }
}

/// Appends `first` followed by `rest` to `target`, skipping duplicates (switching to a hash set once `target` grows
/// past 16 hunks to avoid O(H^2) scans).
fn extend_hunks(target: &mut Vec<HunkId>, first: HunkId, rest: impl Iterator<Item = HunkId>) {
    let mut iter = iter::once(first).chain(rest);
    let (lower, _) = iter.size_hint();

    if target.len() + lower <= 16 {
        for hunk in iter.by_ref() {
            if !target.contains(&hunk) {
                target.push(hunk);
            }

            if target.len() >= 16 {
                break;
            }
        }
    }

    if let Some(next) = iter.next() {
        let mut seen: HashSet<HunkId, PrehashedState> = target.iter().copied().collect();

        for hunk in iter::once(next).chain(iter) {
            if seen.insert(hunk) {
                target.push(hunk);
            }
        }
    }
}
