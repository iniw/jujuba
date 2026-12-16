//! Combined hunk marks on groups of changes, and the files of individual changes that count as reviewed because the
//! user reviewed every hunk of a combined diff across a group of changes currently in the stack.

use std::collections::{BTreeMap, HashMap, HashSet};

use jujuba_model::{ChangeId, HunkId, RepoPath};

use super::{ChangeMarks, FileMarks, PrehashedState, extend_hunks};

/// One or more distinct changes whose combined diff shares marks, kept sorted and deduplicated so that every range
/// touching the same commits names the same key. Usually holds two or more changes; holds a single change when a
/// combined diff differs from any single commit's diff (for example across divergent copies sharing a change ID).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ChangeGroup(Box<[ChangeId]>);

impl ChangeGroup {
    /// Returns the canonical group of `changes`, or `None` if `changes` is empty.
    pub fn new(changes: impl IntoIterator<Item = ChangeId>) -> Option<Self> {
        let mut changes: Vec<ChangeId> = changes.into_iter().collect();
        changes.sort_unstable();
        changes.dedup();

        (!changes.is_empty()).then(|| Self(changes.into_boxed_slice()))
    }

    /// Returns a single-change group for `change`.
    pub(super) fn singleton(change: ChangeId) -> Self {
        Self(Box::new([change]))
    }

    /// The distinct changes in the group, sorted.
    pub fn changes(&self) -> &[ChangeId] {
        &self.0
    }
}

/// Marks on hunks of files in the combined diff of one [`ChangeGroup`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CombinedMarks {
    pub group: ChangeGroup,
    pub files: Vec<FileMarks>,
}

impl CombinedMarks {
    /// Whether there are no hunk marks in any file.
    pub fn is_empty(&self) -> bool {
        self.files.iter().all(|file| file.hunks.is_empty())
    }
}

/// A combined file's selected hunks and constituent per-commit marks, passed to [`super::Marks::missing_combined`] and
/// [`super::Marks::unmarking_combined`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CombinedFileSelection {
    pub group: ChangeGroup,
    pub path: RepoPath,

    /// The selected combined hunks to mark or unmark.
    pub selected: Vec<HunkId>,

    /// Every combined hunk of this file, used when partially unmarking a file that was reviewed individually.
    pub all_hunks: Vec<HunkId>,

    /// The per-commit marks of every constituent commit file in the combined entry.
    pub commit_marks: Vec<ChangeMarks>,

    /// Whether every constituent commit's diff was ready (when `false`, commits are never treated as independently
    /// covering the combined file).
    pub all_commit_diffs_ready: bool,
}

/// What [`super::Marks::unmarking_combined`] takes to unmark combined hunks of selected combined files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CombinedUnmarking {
    /// The per-commit marks to remove, each in the change that holds it.
    pub removed: Vec<ChangeMarks>,

    /// The combined marks to remove, each in the group that holds it.
    pub removed_combined: Vec<CombinedMarks>,

    /// The per-commit marks to set once those of `removed` and `removed_combined` are gone.
    pub kept: Vec<ChangeMarks>,

    /// The combined marks to set to preserve unselected sibling hunks of an individually-reviewed file.
    pub kept_combined: Vec<CombinedMarks>,
}

/// A file in the combined diff of `group` at `path` whose hunks are `hunks`. While every hunk in `hunks` is marked
/// under `(group, path)`, each target in `targets` counts as reviewed in its individual commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoveredGroup {
    pub group: ChangeGroup,

    /// The path of the file in the combined diff, under which combined marks are stored.
    pub path: RepoPath,

    /// The hunks of the combined diff (including [`super::no_net_change_hunk`] for a cancelled-out file).
    pub hunks: Vec<HunkId>,

    /// The per-commit files covered when every hunk in `hunks` is marked.
    pub targets: Vec<CoveredTarget>,
}

/// One commit's file covered by a [`CoveredGroup`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoveredTarget {
    pub change: ChangeId,

    /// The path of the file in `change`, which may differ from the combined path across a rename.
    pub path: RepoPath,

    /// The hunks of the file in `change`.
    pub hunks: Vec<HunkId>,
}

/// Combined marks indexed by canonical [`ChangeGroup`] (ordered lexicographically by sorted `ChangeId`s so every
/// group sharing a lead change `group.changes()[0]` sits in one contiguous range) and path.
pub(super) type CombinedSets =
    BTreeMap<ChangeGroup, HashMap<RepoPath, HashSet<HunkId, PrehashedState>, foldhash::fast::RandomState>>;

/// Active covered groups indexed by `(group, path)`.
pub(super) type CoveredGroups =
    HashMap<ChangeGroup, HashMap<RepoPath, Covered, foldhash::fast::RandomState>, foldhash::fast::RandomState>;

/// Reverse index for one target change from its file path to the `(group, path)` keys covering it.
pub(super) type CoveredPaths = HashMap<RepoPath, Vec<(ChangeGroup, RepoPath)>, foldhash::fast::RandomState>;

/// Covered targets indexed by `(change, path)` so lookups and deduplication stay O(1) without cloning keys.
type CoveredTargetMap = HashMap<
    ChangeId,
    HashMap<RepoPath, HashSet<HunkId, PrehashedState>, foldhash::fast::RandomState>,
    foldhash::fast::RandomState,
>;

/// A [`CoveredGroup`] as [`super::Marks`] keeps it, with its cached `holds` bit updated whenever the group's combined
/// marks change so that asking whether a hunk is reviewed costs an O(1) lookup.
#[derive(Clone, Debug)]
pub(super) struct Covered {
    pub(super) hunks: Vec<HunkId>,
    pub(super) targets: CoveredTargetMap,

    /// Whether every hunk in `hunks` is currently marked under `(group, path)`.
    pub(super) holds: bool,
}

impl Covered {
    pub(super) fn new(
        group: &ChangeGroup,
        path: &RepoPath,
        hunks: Vec<HunkId>,
        targets: Vec<CoveredTarget>,
        combined: &CombinedSets,
    ) -> Self {
        // Merge targets sharing `(change, path)` (e.g. divergent copies with the same `ChangeId`) so every hunk of
        // every copy is covered and `covered_by_target` registers each `(change, path)` once.
        let mut merged = CoveredTargetMap::default();
        for target in targets {
            merged
                .entry(target.change)
                .or_default()
                .entry(target.path)
                .or_default()
                .extend(target.hunks);
        }

        let mut entry = Self {
            hunks,
            targets: merged,
            holds: false,
        };
        entry.update(group, path, combined);

        entry
    }

    /// Updates whether every hunk of the combined diff is marked in `combined`.
    pub(super) fn update(&mut self, group: &ChangeGroup, path: &RepoPath, combined: &CombinedSets) {
        self.holds = !self.hunks.is_empty()
            && combined
                .get(group)
                .and_then(|files| files.get(path))
                .is_some_and(|marked| self.hunks.iter().all(|hunk| marked.contains(hunk)));
    }

    /// The covered hunks for `(change, path)`, if this covered group covers it.
    pub(super) fn target(&self, change: &ChangeId, path: &RepoPath) -> Option<&HashSet<HunkId, PrehashedState>> {
        self.targets.get(change)?.get(path)
    }
}

/// Accumulates [`CombinedMarks`] indexed by `(group, path)` in O(1) per file, avoiding O(F^2) scans over `Vec<FileMarks>`.
#[derive(Default)]
pub(super) struct CombinedMarksBuilder {
    groups: Vec<CombinedMarks>,
    group_indices: HashMap<ChangeGroup, usize, foldhash::fast::RandomState>,
    file_indices: Vec<HashMap<RepoPath, usize, foldhash::fast::RandomState>>,
}

impl CombinedMarksBuilder {
    pub(super) fn push(&mut self, group: &ChangeGroup, path: &RepoPath, hunks: impl IntoIterator<Item = HunkId>) {
        let mut hunks = hunks.into_iter();
        let Some(first) = hunks.next() else {
            return;
        };

        let group_index = match self.group_indices.get(group) {
            Some(&index) => index,
            None => {
                let index = self.groups.len();
                self.groups.push(CombinedMarks {
                    group: group.clone(),
                    files: Vec::new(),
                });
                self.group_indices.insert(group.clone(), index);
                self.file_indices.push(HashMap::default());

                index
            }
        };

        let files = &mut self.groups[group_index].files;
        let file_index = match self.file_indices[group_index].get(path) {
            Some(&index) => index,
            None => {
                let index = files.len();
                files.push(FileMarks {
                    path: path.clone(),
                    hunks: Vec::new(),
                });
                self.file_indices[group_index].insert(path.clone(), index);

                index
            }
        };

        extend_hunks(&mut files[file_index].hunks, first, hunks);
    }

    pub(super) fn extend(&mut self, marks: impl IntoIterator<Item = CombinedMarks>) {
        for group_marks in marks {
            for file in group_marks.files {
                self.push(&group_marks.group, &file.path, file.hunks);
            }
        }
    }

    pub(super) fn hunks_for(&self, group: &ChangeGroup, path: &RepoPath) -> &[HunkId] {
        let Some(&group_index) = self.group_indices.get(group) else {
            return &[];
        };
        let Some(&file_index) = self.file_indices[group_index].get(path) else {
            return &[];
        };

        &self.groups[group_index].files[file_index].hunks
    }

    pub(super) fn finish(self) -> Vec<CombinedMarks> {
        self.groups
    }
}
