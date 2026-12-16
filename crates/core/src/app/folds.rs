//! The files of the stack's commits that jj folded other changes into, as `jj squash` does, whose hunks count as
//! reviewed while the user reviewed each step that the fold made them from, as [`jujuba_review::CarriedFile`] describes.
//!
//! The carried files are derived again for each version of such a commit, and never stored: the marks stay on the
//! changes that the user made them on, so `jj undo` of the fold brings back each change with its own marks.

use std::collections::HashSet;

use itertools::Itertools as _;
use jujuba_model::{ChangeId, CommitId};
use jujuba_repo::ReviewedCommit;
use jujuba_review::CarriedFile;

use crate::app::{App, Effect};

impl App {
    /// Asks a worker for the carried files of the commits of the stack that jj rewrote changes of the review into,
    /// unless it found or looks for those of the versions that the stack shows already, and drops the carried files of
    /// the commits that no longer have such changes. It runs once the app knows which changes went into the stack.
    pub(super) fn find_folds(&mut self) {
        let Some(stack) = &self.stack else {
            return;
        };
        let folded: HashSet<&ChangeId> = self
            .rewritten
            .values()
            .flatten()
            .filter(|change| stack.index_of(change).is_some())
            .collect();

        let gone = self
            .folds
            .extract_if(|change, _| !folded.contains(change))
            .map(|(change, _)| change)
            .collect_vec();

        for change in gone {
            self.marks.set_carried(change.clone(), Vec::new());
            self.marks_changed.insert(change);
        }

        let mut requests = Vec::new();
        for change in folded {
            let Some(index) = stack.index_of(change) else {
                continue;
            };
            let commit = &stack.stack.commits()[index];
            let key = FoldKey {
                commit: commit.metadata.commit_id.clone(),
                version: commit.to_reviewed(),
            };
            if self.folds.get(change).is_some_and(|fold| fold.key == key) {
                continue;
            }

            self.folds.insert(
                change.clone(),
                Fold {
                    key: key.clone(),
                    is_found: false,
                },
            );
            requests.push(FoldRequest {
                change: change.clone(),
                index,
                key,
            });
        }

        if !requests.is_empty() {
            self.effects.push(Effect::FindFolds(Box::new(FoldsRequest {
                stack: stack.stack.clone(),
                folds: requests,
            })));
        }
    }

    /// Makes the hunks of the carried files that a worker found count as reviewed, for the commits whose versions the
    /// app still waits for, or reports why the worker couldn't find them.
    pub(super) fn folds_found(&mut self, found: Vec<FoundFold>) {
        for FoundFold { change, key, result } in found {
            let Some(fold) = self.folds.get_mut(&change).filter(|fold| fold.key == key) else {
                continue;
            };
            fold.is_found = true;
            let files = match result {
                Ok(files) => files,
                // The commit's files count as reviewed only through their own marks, as without a fold.
                Err(error) => {
                    self.report(&error);

                    Vec::new()
                }
            };
            self.marks.set_carried(change.clone(), files);
            self.marks_changed.insert(change);
        }

        self.refresh();
        self.notify_unreviewed();
    }

    /// Whether the app still waits for something that decides what reviews the stack's hunks, until which the progress
    /// may still change: the changes that jj rewrote into the stack's commits, their marks, their carried files, or
    /// active combined-mark coverage.
    pub(super) fn awaits_review(&self) -> bool {
        self.awaits_rewrites
            || self
                .rewritten
                .keys()
                .any(|change| self.marks.marked_in(change).is_none())
            || self.folds.values().any(|fold| !fold.is_found)
            || self.coverage.is_pending()
    }
}

/// The carried files of a commit of the stack, which the app found or looks for.
#[derive(Debug)]
pub(crate) struct Fold {
    /// The version of the commit that the carried files belong to.
    key: FoldKey,

    /// Whether a worker found the carried files, which the marks hold then.
    is_found: bool,
}

/// A version of a commit of the stack, which decides its carried files: the commit that jj recorded, which decides the
/// steps of the fold, and the trees that the stack shows, which differ from the recorded ones after a snapshot of the
/// working copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FoldKey {
    commit: CommitId,
    version: ReviewedCommit,
}

/// A request to find the carried files of commits of `stack`.
#[derive(Debug)]
pub(crate) struct FoldsRequest {
    pub(crate) stack: jujuba_repo::Stack,
    pub(crate) folds: Vec<FoldRequest>,
}

/// A commit of the stack of a [`FoldsRequest`].
#[derive(Debug)]
pub(crate) struct FoldRequest {
    pub(crate) change: ChangeId,

    /// The index of the commit in the stack.
    pub(crate) index: usize,

    pub(crate) key: FoldKey,
}

/// The carried files of a commit of a [`FoldRequest`], or why the worker couldn't find them.
#[derive(Debug)]
pub struct FoundFold {
    pub(crate) change: ChangeId,
    pub(crate) key: FoldKey,
    pub(crate) result: Result<Vec<CarriedFile>, jujuba_repo::FoldError>,
}
