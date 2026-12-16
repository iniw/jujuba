//! The files of a change whose hunks count as reviewed because the user reviewed each step that jj folded into it.

use std::collections::{HashMap, HashSet};

use itertools::Itertools as _;
use jujuba_model::{ChangeId, HunkId, RepoPath};

use super::{MarkSets, PrehashedState};

/// A file of a change that jj folded other changes into, as `jj squash` does, whose change is exactly the chain of the
/// changes that the fold's steps made to it, each starting from the version that the step before left. Its hunks count
/// as reviewed while every step counts as reviewed, because the user then reviewed everything that the file's change
/// holds, although the fold combined the steps' hunks into hunks that the user never saw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CarriedFile {
    pub path: RepoPath,

    /// The hunks of the file in the change's commit.
    pub hunks: Vec<HunkId>,

    /// The steps, in the order of the chain, which is never empty.
    pub steps: Vec<FoldStep>,
}

/// A step of a [`CarriedFile`]: a commit that went into the fold, and its change to the file, which counts as reviewed
/// when the step's change marks every hunk of it, or when the steps that jj folded into the step's commit count as
/// reviewed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoldStep {
    /// The change of the step's commit, which holds the marks that review the step.
    pub change: ChangeId,

    /// The hunks of the step's change to the file, of which there is at least one.
    pub hunks: Vec<HunkId>,

    /// The steps that jj folded into the step's commit, in the order of their chain, or none if the step's change to
    /// the file isn't such a chain.
    pub steps: Vec<FoldStep>,
}

impl FoldStep {
    /// The steps of `steps`, and the steps of each of them, recursively.
    pub(super) fn all(steps: &[Self]) -> impl Iterator<Item = &Self> {
        let mut next = steps.iter().collect_vec();

        std::iter::from_fn(move || {
            let step = next.pop()?;
            next.extend(&step.steps);

            Some(step)
        })
    }

    /// Whether the step's change marks every hunk of the step's change to the file at `path`, in `changes`, the marks
    /// of the loaded changes.
    pub(super) fn is_marked(&self, path: &RepoPath, changes: &Changes) -> bool {
        changes
            .get(&self.change)
            .and_then(|sets| sets.hunks.get(path))
            .is_some_and(|marked| self.hunks.iter().all(|hunk| marked.contains(hunk)))
    }

    /// Whether the step counts as reviewed, with the marks of `changes`.
    fn is_reviewed(&self, path: &RepoPath, changes: &Changes) -> bool {
        self.is_marked(path, changes) || Self::are_reviewed(&self.steps, path, changes)
    }

    /// Whether `steps`, the steps of a chain, count as reviewed, which an empty chain never does.
    fn are_reviewed(steps: &[Self], path: &RepoPath, changes: &Changes) -> bool {
        !steps.is_empty() && steps.iter().all(|step| step.is_reviewed(path, changes))
    }
}

/// The carried files of a change, by path.
pub(super) type CarriedFiles = HashMap<RepoPath, Carried, foldhash::fast::RandomState>;

/// A [`CarriedFile`] as [`Marks`](super::Marks) keeps it, with whether its hunks count as reviewed, which it updates
/// whenever the marks of one of the steps' changes change, so that asking for a hunk costs one lookup.
#[derive(Clone, Debug)]
pub(super) struct Carried {
    pub(super) hunks: HashSet<HunkId, PrehashedState>,
    pub(super) steps: Vec<FoldStep>,

    /// Whether every step counts as reviewed.
    pub(super) holds: bool,
}

impl Carried {
    /// Updates whether the file at `path` counts as reviewed with the marks of `changes`.
    pub(super) fn update(&mut self, path: &RepoPath, changes: &Changes) {
        self.holds = FoldStep::are_reviewed(&self.steps, path, changes);
    }
}

/// The marks of the loaded changes, as [`Marks`](super::Marks) keeps them.
type Changes = HashMap<ChangeId, MarkSets, foldhash::fast::RandomState>;
