use std::{
    collections::{HashMap, HashSet},
    fmt,
    hash::{BuildHasherDefault, Hasher},
    iter,
};

use derive_more::{Add, AsRef, From, Into, Sub, Sum};
use itertools::Itertools as _;
use model::{ChangeId, HunkId, RepoPath};
use xxhash_rust::xxh3::{Xxh3, xxh3_64_with_seed, xxh3_128};

use carry::{Carried, CarriedFiles};
pub use carry::{CarriedFile, FoldStep};

mod carry;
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
/// counts as reviewed through the steps that made it, as [`CarriedFile`] describes.
#[derive(Clone, Debug, Default)]
pub struct Marks {
    changes: HashMap<ChangeId, MarkSets, foldhash::fast::RandomState>,

    /// The changes that jj rewrote into each change, whose marks count for it too.
    rewritten: HashMap<ChangeId, Vec<ChangeId>, foldhash::fast::RandomState>,

    /// The carried files of each change, by path.
    carried: HashMap<ChangeId, CarriedFiles, foldhash::fast::RandomState>,

    /// For each change, the changes whose carried files have a step in it, whose reviewed state its marks change.
    carriers: HashMap<ChangeId, HashSet<ChangeId>, foldhash::fast::RandomState>,
}

impl Marks {
    /// What the user reviewed in `change`, also in the changes that jj rewrote into it, or `None` if its marks aren't
    /// loaded.
    pub fn of(&self, change: &ChangeId) -> Option<ReviewedInChange<'_>> {
        Some(ReviewedInChange {
            own: self.changes.get(change)?,
            rewritten: self.rewritten.get(change).map_or(&[], Vec::as_slice),
            carried: self.carried.get(change),
            marks: self,
        })
    }

    /// The marks that `change` holds itself, without those of the changes that jj rewrote into it and without its
    /// carried files, or `None` if its marks aren't loaded.
    pub fn marked_in(&self, change: &ChangeId) -> Option<ReviewedInChange<'_>> {
        Some(ReviewedInChange {
            own: self.changes.get(change)?,
            rewritten: &[],
            carried: None,
            marks: self,
        })
    }

    /// Makes the marks of other changes count for the changes that jj rewrote them into. `rewritten` holds each change
    /// with the changes that were rewritten into it, and replaces what the call before set. The marks of a rewritten
    /// change that aren't loaded yet count for nothing until they are.
    pub fn set_rewritten(&mut self, rewritten: impl IntoIterator<Item = (ChangeId, Vec<ChangeId>)>) {
        self.rewritten = rewritten.into_iter().collect();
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

    /// What unmarking `marks`, marks of one change, takes. It removes the marks of `marks` that are set, each in the
    /// change that holds it: the change itself, or a change that jj rewrote into it. A carried file with hunks among
    /// `marks` loses the marks of its steps that make it count as reviewed, and its other hunks get marks of their own
    /// in the change, so that they stay reviewed.
    pub fn unmarking(&self, marks: &ChangeMarks) -> Unmarking {
        let mut removed = self.marks_set_by_change(marks).collect_vec();
        let carried = marks.files.iter().filter_map(|file| {
            let carried = self.carried.get(&marks.change)?.get(&file.path)?;
            let unmarks = carried.holds && file.hunks.iter().any(|hunk| carried.hunks.contains(hunk));

            unmarks.then_some((file, carried))
        });
        let mut carried_files = Vec::new();
        for (file, carried) in carried {
            for step in FoldStep::all(&carried.steps) {
                if step.is_marked(&file.path, &self.changes) {
                    add_marks(&mut removed, &step.change, &file.path, &step.hunks);
                }
            }

            carried_files.push((file, carried));
        }

        // The hunks of the carried files that `marks` leaves, which stay reviewed if a mark that isn't removed holds
        // them, and else need a mark of their own.
        let holders = iter::once(&marks.change).chain(self.rewritten.get(&marks.change).into_iter().flatten());
        let is_kept_marked = |path: &RepoPath, hunk: &HunkId| {
            holders.clone().any(|holder| {
                let is_set = self
                    .changes
                    .get(holder)
                    .and_then(|sets| sets.hunks.get(path))
                    .is_some_and(|hunks| hunks.contains(hunk));
                let is_removed = removed.iter().any(|removed| {
                    removed.change == *holder
                        && removed
                            .files
                            .iter()
                            .any(|file| file.path == *path && file.hunks.contains(hunk))
                });

                is_set && !is_removed
            })
        };
        let kept = ChangeMarks {
            change: marks.change.clone(),
            description_hash: None,
            files: carried_files
                .into_iter()
                .filter_map(|(file, carried)| {
                    let hunks = carried
                        .hunks
                        .iter()
                        .filter(|hunk| !file.hunks.contains(hunk) && !is_kept_marked(&file.path, hunk))
                        .copied()
                        .sorted_unstable()
                        .collect_vec();

                    (!hunks.is_empty()).then(|| FileMarks {
                        path: file.path.clone(),
                        hunks,
                    })
                })
                .collect(),
        };

        Unmarking { removed, kept }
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
}

/// What [`Marks::unmarking`] takes to unmark marks of a change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unmarking {
    /// The marks to remove, each in the change that holds it.
    pub removed: Vec<ChangeMarks>,

    /// The marks to set in the change once those of `removed` are gone, which may be empty.
    pub kept: ChangeMarks,
}

/// What the user reviewed in one change whose marks are loaded, and in the changes that jj rewrote into it: a view into
/// [`Marks`] that looks the change up once.
#[derive(Clone, Copy, Debug)]
pub struct ReviewedInChange<'a> {
    own: &'a MarkSets,

    /// The changes that jj rewrote into the change.
    rewritten: &'a [ChangeId],

    carried: Option<&'a CarriedFiles>,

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
        self.sets()
            .any(|sets| sets.hunks.get(path).is_some_and(|reviewed| reviewed.contains(&hunk)))
            || self.carried(path).is_some_and(|carried| carried.contains(&hunk))
    }

    /// The marks of `marks`, marks of this change, that are set if `set`, or else those that aren't.
    pub fn filter(self, mut marks: ChangeMarks, set: bool) -> ChangeMarks {
        marks.description_hash = marks
            .description_hash
            .filter(|&hash| self.is_description_reviewed(hash) == set);
        marks.files.retain_mut(|file| {
            file.hunks
                .retain(|&hunk| self.is_hunk_reviewed(&file.path, hunk) == set);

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

        // The hunks of a file of a change that nothing was rewritten into, and that isn't carried, are looked up in one
        // set.
        if self.rewritten.is_empty() && self.carried(path).is_none() {
            let reviewed = self.own.hunks.get(path);
            return hunks
                .into_iter()
                .map(|hunk| Progress::of_hunk(reviewed.is_some_and(|reviewed| reviewed.contains(&hunk))))
                .sum();
        }

        hunks
            .into_iter()
            .map(|hunk| Progress::of_hunk(self.is_hunk_reviewed(path, hunk)))
            .sum()
    }

    /// The hunks of the carried file at `path` while they count as reviewed.
    fn carried(self, path: &RepoPath) -> Option<&'a HashSet<HunkId, PrehashedState>> {
        let carried = self.carried?.get(path)?;

        carried.holds.then_some(&carried.hunks)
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

/// Adds the marks of `hunks`, hunks of the file at `path` of `change`, to `marks`, in the entry of `change` and of the
/// path if it has them, and leaves out the hunks that it has already.
fn add_marks(marks: &mut Vec<ChangeMarks>, change: &ChangeId, path: &RepoPath, hunks: &[HunkId]) {
    let index = match marks.iter().position(|marks| marks.change == *change) {
        Some(index) => index,
        None => {
            marks.push(ChangeMarks {
                change: change.clone(),
                description_hash: None,
                files: Vec::new(),
            });

            marks.len() - 1
        }
    };
    let files = &mut marks[index].files;
    let index = match files.iter().position(|file| file.path == *path) {
        Some(index) => index,
        None => {
            files.push(FileMarks {
                path: path.clone(),
                hunks: Vec::new(),
            });

            files.len() - 1
        }
    };
    let file = &mut files[index];

    for hunk in hunks {
        if !file.hunks.contains(hunk) {
            file.hunks.push(*hunk);
        }
    }
}
