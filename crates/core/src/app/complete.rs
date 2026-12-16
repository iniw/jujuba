//! Whether the panes draw complete what the state names: the rows of the selection's document with their diffs and
//! highlights, and the progress of the rows of the stack and files panes. While they don't, the screen keeps showing
//! the panes of the last frame that drew them complete, as [`view::Hold`](crate::view::Hold) describes.

use jujuba_outline::Part;

use crate::{
    app::{App, FilesLineRef, FilesPaneLines, Loading, Pane, StackLineRef},
    commits::{CommitModel, DiffState},
};

impl App {
    /// Whether the visible rows of the stack, files and diff panes draw everything that the state names, rather than a
    /// placeholder, an evolution entry that a worker hasn't listed yet, a progress that waits for a diff, for marks or
    /// for carried files, a row without its highlights, the matches of a search for texts that changed, or comments and
    /// marks that wait for a worker to find where they show. A failed diff shows its error, which is complete.
    pub fn panes_draw_complete(&self) -> bool {
        if self.blocking_error().is_some() {
            return true;
        }
        if self.stack.is_none()
            || self.selection.is_awaiting()
            || self.awaits_evolution()
            || self.highlights_stale_matches()
            || self.awaits_review()
            || self.comments.awaits_workers()
            || self.comment_head.awaits_workers()
        {
            return false;
        }

        // The selection's document, which a worker may still be listing.
        let scope = self.scope(&self.selection);

        match scope.and_then(|scope| scope.listed).map(|listed| &listed.loading) {
            _ if scope.is_none() && self.selection.commits().is_some() => return false,
            Some(Loading::Listing { .. }) if !self.document().has_entries() => return false,
            _ => {}
        }

        let panes = self.panes();
        let visible = |pane: Pane| {
            let first = self.scrolls.first(pane) as usize;

            first..first + usize::from(panes.body(pane).height)
        };

        let stack = self.stack_pane_lines();
        let lines = visible(Pane::Stack);
        let lines = &stack.lines[lines.start.min(stack.lines.len())..lines.end.min(stack.lines.len())];
        let commits_complete = lines.iter().all(|line| {
            let StackLineRef::Commit(commit) = *line else {
                return true;
            };
            let Some(model) = self.stack_document.commits.get(commit) else {
                return true;
            };
            self.progress
                .commit(commit)
                .is_none_or(|progress| progress.total.is_known())
                || !self.waits_for_progress(model, 0..model.files().len())
        });

        let files_complete = FilesPaneLines::new(self).is_none_or(|lines| {
            let progress = self.document_progress(lines.commit.index_in_parent());
            let first_file = lines.model.first_file_entry();
            let visible = visible(Pane::Files);

            (visible.start..visible.end.min(lines.count())).all(|line| {
                let (FilesLineRef::Row(_), Some(progress), Some(row)) = (lines.line(line), progress, lines.row(line))
                else {
                    return true;
                };

                // The entries of the row: an entry, or those that a folder holds.
                let entries = match row {
                    Part::Node(entry) => entry.index_in_parent()..entry.index_in_parent() + 1,
                    Part::Folder(folder) => {
                        let first = folder.first().index_in_parent();

                        first..first + folder.entries().len()
                    }
                };
                let files = entries.start.saturating_sub(first_file)..entries.end.saturating_sub(first_file);

                progress.entries(entries).is_known() || !self.waits_for_progress(lines.model, files)
            })
        });

        let diff_complete = {
            let document = self.document();
            let heights = self.diff_row_heights();
            let window = heights.window();
            let scroll = self.scrolls.diff_scroll();
            let height = u32::from(panes.body(Pane::Diff).height);
            let end = scroll.visible_end(window.len(), height, |index| heights.height(index));

            self.draws_complete(document, window.rows(scroll.row..end))
        };

        commits_complete && files_complete && diff_complete
    }

    /// Whether the progress of `model`, a commit of a document, waits for the marks of one of its changes or for the
    /// diff of one of its files at the indices `files`, rather than being unknown for good, as a failed diff's is.
    fn waits_for_progress(&self, model: &CommitModel, files: std::ops::Range<usize>) -> bool {
        model.changes().iter().any(|change| self.marks.of(change).is_none())
            || model.files()[files]
                .iter()
                .any(|file| matches!(file.diff, DiffState::Pending))
    }
}
