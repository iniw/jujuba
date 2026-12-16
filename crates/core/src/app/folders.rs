//! The folders of the files pane: the keys open and close them, and the folders that hide the selection open, so that
//! the files pane always shows the selection's row.

use itertools::Itertools as _;
use jujuba_outline::Part;

use crate::app::{App, Depth};

impl App {
    /// Opens the selected folder in the files pane, if the head of the selection is a folder. The selection stays on
    /// it. Quietly does nothing outside a folder in the files pane.
    pub(super) fn open_folder(&mut self) {
        if self.list().is_some() || self.selection.depth() != Depth::Files {
            return;
        }
        let Some(key) = self.with_head_part(|part| match part {
            Part::Folder(folder) => Some(folder.key().clone()),
            Part::Node(_) => None,
        }) else {
            return;
        };
        self.view_options.folds.open(&key);
    }

    /// Closes the innermost open folder of the files pane that holds the selection's head, which is the head itself
    /// when it is an open folder, and selects it. Quietly does nothing outside a folder in the files pane.
    pub(super) fn close_folder(&mut self) {
        if self.list().is_some() || self.selection.depth() != Depth::Files {
            return;
        }
        let folds = &self.view_options.folds;
        let folder = self.with_head_part(|part| {
            let folder = match part {
                Part::Folder(folder) if !folds.is_closed(folder.key()) => Some(folder),
                part => folds.parent_row(part),
            }?;

            Some((Part::Folder(folder).id(), folder.key().clone()))
        });
        let Some((id, key)) = folder else {
            return;
        };
        self.view_options.folds.close(key);
        self.select_part(id);
        self.stop_extending();
    }

    /// Opens the closed folders that hold an end of the files pane's part of the selection, so that its rows show,
    /// wherever it landed, as after a list, a search, a click, an undo or a restore.
    pub(super) fn open_folders_around_selection(&mut self) {
        let Some(nodes) = self.selection.inside().and_then(|inside| inside.files.found()) else {
            return;
        };
        let Some(scope) = self
            .scope(&self.selection)
            .filter(|scope| nodes.is_in(&scope.document.tree))
        else {
            return;
        };
        let tree = &scope.document.tree;
        let folds = &self.view_options.folds;
        let closed = [nodes.anchor_part(tree), nodes.head_part(tree)]
            .into_iter()
            .flat_map(|part| folds.closed_around(part))
            .map(|folder| folder.key().clone())
            .collect_vec();

        for key in closed {
            self.view_options.folds.open(&key);
        }
    }

    /// Returns what `found` finds in the head of the files pane's part of the selection, in the document of the
    /// selection's range.
    fn with_head_part<R>(&self, found: impl FnOnce(Part<'_, jujuba_model::HunkId>) -> Option<R>) -> Option<R> {
        let nodes = self.selection.entries()?;
        let scope = self.scope(&self.selection)?;
        let tree = &scope.document.tree;

        found(nodes.is_in(tree).then(|| nodes.head_part(tree))?)
    }
}
