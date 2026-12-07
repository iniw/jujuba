//! The mouse: a click selects the node under the pointer, a drag in the diff pane extends the selection to the node
//! under the pointer, and the wheel does what `j` and `k` do.

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use keymap::Action;
use outline::PartId;
use ratatui::layout::Position;

use crate::{
    app::{App, Depth, OverlayState, Pane},
    view::{self, Panes},
};

impl App {
    /// Handles `event`, and returns whether it changed anything, which a move or a button that the app doesn't use
    /// doesn't.
    pub(super) fn mouse(&mut self, event: MouseEvent) -> bool {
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
        let item = view::list_panel_item_at(self, self.area(), position);
        let part = view::part_at(self, self.area(), position);
        self.begin_input();
        if let Some(index) = item {
            self.modes.close_overlays();
            self.select_in_list_panel(index);
            return;
        }
        let Some(part) = part else {
            return;
        };
        self.modes.focus_tree();
        self.select_part(part);
    }

    /// Extends the selection inside its range to the node under `position` in the diff pane, at the selection's
    /// level, and returns whether it did. A drag does nothing while a text input or a list is open, because the keys
    /// then move something else.
    fn drag(&mut self, position: Position) -> bool {
        if self.modes.input().is_some() || self.list().is_some() {
            return false;
        }
        let diff = Panes::new(self.area(), self).body(Pane::Diff);
        if !diff.contains(position) {
            return false;
        }

        // The diff pane shows nodes inside the commits, which a selection of commits can't extend to.
        if self.selection.depth() == Depth::Stack {
            return false;
        }
        let Some(part @ PartId::Node(_)) = view::part_at(self, self.area(), position) else {
            return false;
        };
        self.go_to_part(part, true);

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
}
