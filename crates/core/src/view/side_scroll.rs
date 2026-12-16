//! How far each pane is scrolled sideways.
//!
//! Following the UI-as-data boundary of [`super`], this lives in [`super::ViewState`] rather than [`crate::app::App`],
//! because nothing that the app or its behaviour tests do depends on horizontal scroll: the app only emits a
//! [`SideScroll`] request that [`crate::Session::handle`] drains here, and the view, which knows how wide the text of
//! the rows in view is, decides how far the change goes.

use crate::app::{Pane, SideScroll};

/// The first column of text that each pane shows, and how far each pane could scroll in the last frame that drew it.
#[derive(Default)]
pub(crate) struct SideScrolls {
    columns: [u16; 4],

    /// The furthest column that each pane could scroll to in the last frame that drew it.
    limits: [u16; 4],
}

impl SideScrolls {
    /// The first column of text that `pane` shows.
    pub(super) fn column(&self, pane: Pane) -> u16 {
        self.columns[pane as usize]
    }

    /// Does what `scroll` asks for. A pane scrolls no further than the text of the rows that its last frame showed.
    pub(crate) fn apply(&mut self, scroll: SideScroll) {
        match scroll {
            SideScroll::By { pane, columns } => {
                let column = &mut self.columns[pane as usize];
                *column = column.saturating_add_signed(columns).min(self.limits[pane as usize]);
            }
            SideScroll::Reset(pane) => self.columns[pane as usize] = 0,
        }
    }

    /// Records the furthest column that `pane` can scroll to, as the frame being drawn measured it.
    pub(super) fn set_limit(&mut self, pane: Pane, limit: u16) {
        self.limits[pane as usize] = limit;
    }
}
