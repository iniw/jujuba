//! How much of each file and commit the user reviewed, computed again only for the commits that changed or whose marks
//! changed, rather than on every frame.

use std::{
    collections::{HashMap, HashSet},
    iter,
    ops::Range,
};

use itertools::Itertools as _;
use model::ChangeId;
use review::{Marks, Progress};

use crate::commits::{CommitModel, Revision};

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
    /// The progress of `model`, a range of several commits, as `stack` counts the progress of its commits, which
    /// `commit` finds by change: for each file the sum of the progress of the commits' files that it stands for. The
    /// range shows no descriptions, so its total is that of its files.
    pub(crate) fn combined<'a>(
        model: &CommitModel,
        stack: &ReviewProgress,
        commit: impl Fn(&ChangeId) -> Option<(usize, &'a CommitModel)>,
    ) -> Self {
        let progress = |change: &ChangeId| {
            let (index, model) = commit(change)?;
            Some((stack.commit(index)?, model))
        };
        let files = model
            .combined_files()
            .unwrap_or_default()
            .iter()
            .map(|combined_file| {
                combined_file
                    .commit_files
                    .iter()
                    .map(|file| {
                        progress(&file.change)
                            .and_then(|(progress, model)| {
                                let file = model.files().binary_search_by(|file| file.path.cmp(&file.path)).ok()?;
                                progress.files.get(file).copied()
                            })
                            .unwrap_or_else(Progress::unknown)
                    })
                    .sum()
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
            match marks.of(&description.change) {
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
