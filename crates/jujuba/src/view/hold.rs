//! The hold of the panes: for up to [`HOLD_LIMIT`], the screen doesn't show less of the stack, files and diff panes
//! than the frame before it, as when a key moves to a file whose diff or highlights aren't ready, or a reload brings
//! diffs that aren't. The app changes its state at once. While the state's panes don't draw complete, the screen keeps
//! showing the panes of the last frame that drew them complete, so that a slow diff never keeps the panes from
//! following the keys or the agent for long, and never flashes an empty pane across a reload. Along with
//! [`super::fields`], this upholds the stable-layout principle of [`super`]. The statusline, the list panel and the
//! overlays draw the state all along.
//!
//! Because nothing in [`crate::app`] depends on whether a previous frame is held on screen, [`Hold`] lives in
//! [`super::ViewState`] and [`crate::Session::handle`] checks it before forwarding mouse clicks.

use std::time::{Duration, Instant};

use ratatui::{buffer::Buffer, layout::Rect};

/// The panes of the last frame in which they were complete, and whether the screen shows them rather than the panes of
/// the current state.
#[derive(Default)]
pub(crate) struct Hold {
    /// The last frame whose panes drew complete, until a frame draws incomplete panes after the hold.
    complete: Option<CompleteFrame>,
}

impl Hold {
    /// Copies the panes of the last complete frame into `buffer` and returns `true`, while the screen keeps showing
    /// them at `now`: while the state's panes don't draw complete (`complete` is false), only in the same `areas`, and
    /// for at most [`HOLD_LIMIT`]. Returns `false` when the state's panes should draw.
    pub(super) fn keeps(&mut self, complete: bool, areas: [Rect; 3], now: Instant, buffer: &mut Buffer) -> bool {
        let Some(kept) = self.complete.as_mut() else {
            return false;
        };
        if complete || kept.areas != areas || now - *kept.since.get_or_insert(now) >= HOLD_LIMIT {
            kept.since = None;
            return false;
        }

        for area in areas {
            for y in area.top()..area.bottom() {
                let row = buffer.index_of(area.x, y)..buffer.index_of(area.x, y) + usize::from(area.width);
                buffer.content[row.clone()].clone_from_slice(&kept.cells.content[row]);
            }
        }

        true
    }

    /// Records that the panes in `areas` of `buffer`, the frame being drawn, show the state, and keeps them if they
    /// drew complete. A frame whose panes drew incomplete ends the hold until a
    /// frame draws them complete again, so that the panes never go back to an earlier frame.
    pub(super) fn drew(&mut self, complete: bool, areas: [Rect; 3], buffer: &Buffer) {
        if !complete {
            self.complete = None;
            return;
        }

        match &mut self.complete {
            Some(kept) => {
                kept.cells.area = buffer.area;
                kept.cells.content.clone_from(&buffer.content);
                kept.areas = areas;
            }
            None => {
                self.complete = Some(CompleteFrame {
                    cells: buffer.clone(),
                    areas,
                    since: None,
                });
            }
        }
    }

    /// How long until the hold ends, if the frame that the screen shows is the first that the hold kept, so that the
    /// host draws a frame then.
    pub(crate) fn ends_in(&self, now: Instant) -> Option<Duration> {
        self.complete
            .as_ref()
            .and_then(|kept| kept.since)
            .filter(|&since| since == now)
            .map(|_| HOLD_LIMIT)
    }

    /// Whether the screen shows the kept panes of a hold whose time is up at `now`, so that the next frame draws the
    /// state's.
    pub(crate) fn has_ended(&self, now: Instant) -> bool {
        self.complete
            .as_ref()
            .and_then(|kept| kept.since)
            .is_some_and(|since| now - since >= HOLD_LIMIT)
    }

    /// Whether the screen shows a kept pane at `x`, `y`, which shows an earlier frame than the state's.
    pub(crate) fn covers(&self, x: u16, y: u16) -> bool {
        self.complete
            .as_ref()
            .is_some_and(|kept| kept.since.is_some() && kept.areas.iter().any(|area| area.contains((x, y).into())))
    }
}

/// How long the panes keep showing the last frame that drew them complete while the state's panes draw incomplete.
pub(crate) const HOLD_LIMIT: Duration = Duration::from_millis(150);

/// What a frame whose panes drew complete showed of them.
struct CompleteFrame {
    /// The frame's cells, of which those in `areas` show the panes.
    cells: Buffer,

    /// The areas of the stack, files and diff panes.
    areas: [Rect; 3],

    /// Since when the screen shows the frame's panes rather than the state's, while it does.
    since: Option<Instant>,
}
