//! The start of the app, which shows where the review stands: once the stack of the range under review and the marks
//! of its commits arrive, the app selects, in the stack pane, the commit of the first item in review order that isn't
//! reviewed. The user's first input ends the start, so that a slow diff never moves a selection that the user already
//! moved.

use crate::app::{App, Selection, lists::ReviewTarget};

impl App {
    /// Selects the commit of the first unreviewed item once the item is known, if the start still waits for it. It runs
    /// after each event and before each frame, but never while an event is handled, so that it sees everything that the
    /// event changed.
    pub(super) fn advance_startup(&mut self) {
        let Some(stack) = &self.stack else {
            return;
        };
        if !self.selects_first_unreviewed || self.awaits_review() || !self.first_unreviewed_is_known() {
            return;
        }

        self.selects_first_unreviewed = false;
        // If nothing is left to review, the newest commit stays selected.
        if let Some((index, _)) = self.unreviewed.get(0) {
            self.selection = Selection::commit(stack, index);
            self.prefetch_startup_evolution();
        }
    }

    /// Whether the first unreviewed item is known: the commits from the oldest up to the first one with something
    /// unreviewed have their diffs, so that the item is the first in review order.
    fn first_unreviewed_is_known(&self) -> bool {
        // The commits come newest first, and review order starts at the oldest.
        for index in (0..self.stack_document.commits.len()).rev() {
            let Some(progress) = self.progress.commit(index) else {
                return false;
            };
            if !progress.total.is_known() {
                // The description comes before the files, so its commit can be selected before its files are diffed.
                return progress
                    .description
                    .is_some_and(|description| description.is_known() && !description.is_complete())
                    && matches!(self.unreviewed.get(0), Some((first, ReviewTarget::Description(_))) if first == index);
            }
            if progress.total.reviewed() < progress.total.total() {
                return true;
            }
        }

        !self.stack_document.commits.is_empty()
    }
}
