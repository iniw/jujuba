//! The mouse: a click selects the node under the pointer, a drag in the diff pane extends the selection to the node
//! under the pointer, and the wheel does what `j` and `k` do.
//!
//! Like keyboard navigation and lists, mouse actions move the one [`Selection`](super::Selection) directly (see
//! [`super::selection`]) and reuse the same [`Action`] rules from [`jujuba_keymap`], so clicking and dragging produce the
//! same state as reaching that node with keys.

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use jujuba_keymap::Action;
use jujuba_outline::{Part, PartId};
use ratatui::layout::Position;

use crate::app::{App, Depth, FilesPaneLines, Item, OverlayState, Pane, Row};

impl App {
    /// Handles `event`, and returns whether it changed anything, which a move or a button that the app doesn't use
    /// doesn't.
    pub fn mouse(&mut self, event: MouseEvent) -> bool {
        let position = Position::new(event.column, event.row);

        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => self.click(position),
            MouseEventKind::Drag(MouseButton::Left) => return self.drag(position),
            MouseEventKind::ScrollDown => self.wheel(true),
            MouseEventKind::ScrollUp => self.wheel(false),
            _ => return false,
        }

        true
    }

    /// Selects the node or the folder under `position`, as the only part of the selection: a click closes the menus,
    /// view mode, every open list and extend mode. A click in the stack pane selects its commit, and a click in the
    /// files or the diff pane selects a node inside the shown range. A click on an item of the list panel closes only
    /// the menus and view mode, and moves the list's cursor there, opening its list if it is closed. The comment
    /// editor, the search prompt and the pickers cover the panes, so a click doesn't reach the panes while one of them
    /// is open.
    fn click(&mut self, position: Position) {
        if self.modes.input().is_some() {
            return;
        }

        // What the click hits is what the last frame showed.
        let item = self.list_panel_item_at(position);
        let clicked = self.node_or_folder_at(position);
        self.begin_input();
        if let Some(index) = item {
            self.modes.close_overlays();
            self.stop_extending();
            self.select_in_list_panel(index);
            return;
        }
        let Some(clicked) = clicked else {
            return;
        };

        self.modes.focus_tree();
        self.stop_extending();
        self.select_part(clicked);
    }

    /// Extends the selection inside its range to the node under `position` in the diff pane, at the selection's
    /// level, and returns whether it did. A drag does nothing while a text input or a list is open, because the keys
    /// then move something else.
    fn drag(&mut self, position: Position) -> bool {
        if self.modes.input().is_some() || self.list().is_some() {
            return false;
        }

        let diff = self.panes().body(Pane::Diff);
        if !diff.contains(position) {
            return false;
        }

        // The diff pane shows nodes inside the commits, which a selection of commits can't extend to.
        if self.selection.depth() == Depth::Stack {
            return false;
        }
        let Some(node @ PartId::Node(_)) = self.node_or_folder_at(position) else {
            return false;
        };
        self.go_to_part(node, true);

        true
    }

    /// Turns the wheel one step, down if `down`: it does what `j` does, or `k` for a step up, wherever the pointer is.
    /// So it moves the picker's row, the open list's cursor, or else the selection at its level, and closes the menus
    /// as a key of a menu does.
    fn wheel(&mut self, down: bool) {
        match self.modes.input() {
            Some(OverlayState::Editor(_) | OverlayState::Search(_)) => {}
            Some(OverlayState::Picker(_)) | None => {
                self.modes.close_menus();
                self.perform(if down { Action::Next } else { Action::Previous });
            }
        }
    }

    /// What a click at `position` selects: the node of the row or line under it in the diff pane or the
    /// stack pane, or the entry or folder of the row under it in the files pane. It belongs to the document that
    /// the files and diff panes show, or for the stack pane, to the stack's document.
    pub fn node_or_folder_at(&self, position: Position) -> Option<PartId> {
        let panes = self.panes();
        let pane = panes.at(position)?;

        let shown = match pane {
            Pane::Diff => {
                let body = panes.body(pane);
                if !body.contains(position) {
                    return None;
                }

                let document = self.document();
                let heights = self.diff_row_heights();
                let window = heights.window();
                let y_offset = u32::from(position.y - body.y);
                let line = self
                    .scrolls
                    .diff_scroll()
                    .row_at_offset(y_offset, window.len(), |index| heights.height(index))?;
                let row = window.rows(line..line + 1).next()?;

                match document.layout.row(row)? {
                    // A comment selects the node that it shows under.
                    Row {
                        commit,
                        item: Item::Comment { slot, .. },
                        ..
                    } => self.comment_node_in(self.document(), self.document().placements.comment(commit, slot).id),
                    // Side by side, the right half of a row shows the line of the new side.
                    _ => document.node_at(row, position.x >= body.x + body.width / 2),
                }
                .map(Part::Node)
            }
            // A comment selects the row that it shows under.
            Pane::Files => {
                let body = panes.body(pane);
                if !body.contains(position) {
                    return None;
                }

                let index = self.scrolls.first(pane) as usize + usize::from(position.y - body.y);
                let lines = FilesPaneLines::new(self)?;

                (index < lines.count()).then(|| lines.row(index)).flatten()
            }
            Pane::Stack => {
                let body = panes.body(pane);
                if !body.contains(position) {
                    return None;
                }

                let index = self.scrolls.first(pane) as usize + usize::from(position.y - body.y);
                let commit = self.stack_pane_lines().commit(index)?;

                self.stack_document.tree.root().child(commit).map(Part::Node)
            }
            Pane::List => return None,
        };

        shown.map(Part::id)
    }

    /// The index of the item that a click at `position` selects in the list panel, if the panel shows one there.
    pub fn list_panel_item_at(&self, position: Position) -> Option<usize> {
        let body = self.panes().body(Pane::List);
        if !body.contains(position) {
            return None;
        }

        let index = self.scrolls.first(Pane::List) as usize + usize::from(position.y - body.y);

        (index < self.panel_list().items.len()).then_some(index)
    }
}
