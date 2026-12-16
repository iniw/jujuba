//! How much of each file and commit the user reviewed, derived from the current diffs and [`Marks`]. Counts are cached
//! per commit [`Revision`] and computed again only for commits whose diffs or marks changed, rather than on every
//! frame (see the review and performance principles in [`super`]).

use std::{
    collections::{HashMap, HashSet},
    iter,
    ops::Range,
};

use itertools::Itertools as _;
use jujuba_model::ChangeId;
use jujuba_review::{ChangeGroup, Marks, Progress};

use crate::commits::{CombinedMarkKey, CommitFile, CommitModel, Revision};

/// The progress of every commit of the stack and of its files.
#[derive(Default)]
pub(crate) struct ReviewProgress {
    commits: Vec<CommitProgress>,

    /// The progress of all commits together.
    stack: Progress,

    /// The largest total of any single commit in the stack.
    max_commit_total: usize,

    /// The revision of the counts, which changes when any count changes.
    revision: Revision,
}

impl ReviewProgress {
    /// Counts the progress of the commits that changed since the last count, or whose changes are among
    /// `marks_changed`, the changes whose marks changed, and returns whether a count changed.
    pub(crate) fn update(&mut self, commits: &[CommitModel], marks: &Marks, marks_changed: &HashSet<ChangeId>) -> bool {
        let is_current = marks_changed.is_empty()
            && self.commits.len() == commits.len()
            && self
                .commits
                .iter()
                .zip(commits)
                .all(|(progress, commit)| progress.revision == commit.revision());
        if is_current {
            return false;
        }

        let mut old: HashMap<Revision, CommitProgress> = self
            .commits
            .drain(..)
            .map(|progress| (progress.revision, progress))
            .collect();
        self.commits = commits
            .iter()
            .map(|commit| {
                old.remove(&commit.revision())
                    .filter(|_| !marks_changed.contains(&commit.change))
                    .unwrap_or_else(|| CommitProgress::new(commit, marks))
            })
            .collect();
        self.stack = self.commits.iter().map(|commit| commit.total).sum();
        self.max_commit_total = self
            .commits
            .iter()
            .map(|commit| commit.total.total())
            .max()
            .unwrap_or(0);
        self.revision = Revision::next();

        true
    }

    /// The revision of the counts, which changes when any count changes.
    pub(crate) fn revision(&self) -> Revision {
        self.revision
    }

    /// The progress of the commit at `index` of the stack.
    pub(crate) fn commit(&self, index: usize) -> Option<&CommitProgress> {
        self.commits.get(index)
    }

    /// The progress of the commits of the stack.
    pub(crate) fn stack(&self) -> Progress {
        self.stack
    }

    /// The largest total of any single commit in the stack.
    pub(crate) fn max_commit_total(&self) -> usize {
        self.max_commit_total
    }

    /// Whether every constituent commit file in `commit_files` is complete in `self`, or `None` while the marks of any
    /// change in `group` or `commit_files` aren't loaded yet.
    pub(crate) fn are_commit_files_complete(
        &self,
        first: usize,
        group: &ChangeGroup,
        commit_files: &[CommitFile],
        commits: &[CommitModel],
        marks: &Marks,
    ) -> Option<bool> {
        for change in group.changes() {
            marks.of(change)?;
        }

        let mut all_complete = !commit_files.is_empty();

        for source in commit_files {
            let index = first + source.commit;
            let commit = commits.get(index)?;
            marks.of(&commit.change)?;

            if all_complete {
                all_complete = commit
                    .file(&source.path)
                    .and_then(|(file_index, _)| self.commit(index)?.files.get(file_index).copied())
                    .is_some_and(Progress::is_complete);
            }
        }

        Some(all_complete)
    }
}

/// The progress of a commit and of its parts.
pub(crate) struct CommitProgress {
    /// The revision of the commit that the progress counts.
    revision: Revision,

    /// The progress of the description and all files together.
    pub(crate) total: Progress,

    /// The progress of the description, or `None` for a range of several commits, which shows none. An empty
    /// description has nothing to review, so its progress is `0/0`.
    pub(crate) description: Option<Progress>,

    /// The progress of each file, in the order of the commit's files.
    pub(crate) files: Vec<Progress>,

    /// The progress of the entries before each entry, the description and then the files, and after the last, of all
    /// entries.
    sums: Vec<Progress>,
}

impl CommitProgress {
    /// The progress of each combined file, counting the hunks of the combined diff itself. A combined hunk of a
    /// multi-commit file counts as reviewed if it is marked in the group's combined marks or if every constituent
    /// commit file is already complete in `stack`. `first` is the index in `commits` and `stack` of the newest commit
    /// of the range.
    pub(crate) fn combined(
        model: &CommitModel,
        stack: &ReviewProgress,
        marks: &Marks,
        first: usize,
        commits: &[CommitModel],
    ) -> Self {
        let files = model
            .files()
            .iter()
            .zip(model.combined_files().unwrap_or_default())
            .map(|(file, combined_file)| {
                let Some(hunks) = file.hunk_ids() else {
                    return Progress::unknown();
                };

                match &combined_file.mark_key {
                    Some(CombinedMarkKey::Group(group)) => {
                        let Some(all_commits_complete) =
                            stack.are_commit_files_complete(first, group, &combined_file.commit_files, commits, marks)
                        else {
                            return Progress::unknown();
                        };

                        if all_commits_complete {
                            let total = hunks.count();

                            Progress::known(total, total)
                        } else {
                            let direct = marks.combined_file_marks(group, &file.path);

                            hunks.map(|hunk| Progress::of_hunk(direct.contains(hunk))).sum()
                        }
                    }
                    Some(CombinedMarkKey::Direct { commit, path }) => match marks.of(&commits[first + commit].change) {
                        Some(reviewed) => reviewed.file_progress(path, Some(hunks)),
                        None => Progress::unknown(),
                    },
                    None => Progress::unknown(),
                }
            })
            .collect_vec();

        Self::with_entries(model.revision(), None, files)
    }

    /// The progress of the entries at the indices `entries` together, in a time that doesn't grow with their number.
    pub(crate) fn entries(&self, entries: Range<usize>) -> Progress {
        self.sums[entries.end] - self.sums[entries.start]
    }

    /// The progress of the entry at `entry` of the commit: the description, or a file after it.
    pub(crate) fn entry(&self, entry: usize) -> Option<Progress> {
        match entry.checked_sub(usize::from(self.description.is_some())) {
            None => self.description,
            Some(file) => self.files.get(file).copied(),
        }
    }

    /// The progress of `commit` with `marks`.
    fn new(commit: &CommitModel, marks: &Marks) -> Self {
        // A change whose marks aren't loaded has an unknown progress, rather than none.
        let reviewed = marks.of(&commit.change);
        let files = commit
            .files()
            .iter()
            .map(|file| match reviewed {
                None => Progress::unknown(),
                Some(reviewed) => reviewed.file_progress(&file.path, file.hunk_ids()),
            })
            .collect_vec();
        let description = commit.description().map(|description| {
            // An empty description has nothing to review, also when the store holds a mark for it.
            if description.is_empty() {
                return Progress::default();
            }

            match reviewed {
                Some(reviewed) => reviewed.description_progress(description.hash),
                None => Progress::unknown(),
            }
        });

        Self::with_entries(commit.revision(), description, files)
    }

    /// The progress of the commit of `revision`, whose description and files have the progress `description` and
    /// `files`.
    fn with_entries(revision: Revision, description: Option<Progress>, files: Vec<Progress>) -> Self {
        let sums: Vec<Progress> = iter::once(Progress::default())
            .chain(
                description
                    .iter()
                    .chain(&files)
                    .scan(Progress::default(), |sum, &progress| {
                        *sum = *sum + progress;

                        Some(*sum)
                    }),
            )
            .collect();

        Self {
            revision,
            total: sums[sums.len() - 1],
            description,
            files,
            sums,
        }
    }
}
