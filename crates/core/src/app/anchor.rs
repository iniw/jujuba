//! Keeps what the diff pane shows on its screen rows when a reload adds or removes rows above it, such as lines that
//! the agent prepends to the shown file: the pane keeps the position on its row while it shows the position, and
//! otherwise the node at its top row. Together with [`crate::view::Hold`] and the field layout in [`crate::view`],
//! this keeps the screen from jumping across live reloads.

use jujuba_model::HunkId;
use jujuba_outline::Step;

use crate::app::{App, DiffScroll};

impl App {
    /// What the diff pane shows now, which [`keep_anchor`](Self::keep_anchor) keeps on its row.
    pub fn anchor(&self) -> Anchor {
        let height = self.diff_body_height();
        if height == 0 {
            return Anchor(None);
        }

        let document = self.document();
        let heights = self.diff_row_heights();
        let window = heights.window();
        let scroll = self.scrolls.diff_scroll();
        let position = window.index(document.layout.rows_of(self.position().node()).start);

        let position_offset = if position == scroll.row {
            Some(AnchorOffset::Inside {
                rows_above: 0,
                sub_row: scroll.sub_row,
            })
        } else {
            scroll
                .visual_offset_of(DiffScroll::row(position), window.len(), height, |index| {
                    heights.height(index)
                })
                .map(AnchorOffset::ScreenRow)
        };

        let node = match position_offset {
            Some(offset) => Some((AnchorNode::Position, offset)),
            None => document.node_at_row(window.row(scroll.row)).map(|node| {
                let start = window.index(document.layout.rows_of(node).start);
                let offset = AnchorOffset::Inside {
                    rows_above: scroll.row.saturating_sub(start),
                    sub_row: scroll.sub_row,
                };

                (AnchorNode::Top(Step::path(node).collect()), offset)
            }),
        };

        Anchor(node)
    }

    /// Scrolls the diff pane so that what `anchor` found shows on the same row, as far as the pane's rows go.
    pub fn keep_anchor(&mut self, Anchor(anchor): Anchor) {
        let Some((node, offset)) = anchor else {
            return;
        };

        let height = self.diff_body_height();
        let document = self.document();
        let heights = self.diff_row_heights();
        let window = heights.window();
        let row = match &node {
            AnchorNode::Position => document.layout.rows_of(self.position().node()).start,
            AnchorNode::Top(path) => document.layout.rows_of(document.tree.find(path)).start,
        };
        let index = window.index(row);

        let shifted = match offset {
            AnchorOffset::ScreenRow(screen_row) => {
                DiffScroll::row(index).retreat(screen_row, |index| heights.height(index))
            }
            AnchorOffset::Inside { rows_above, sub_row } => {
                let top_row = index.saturating_add(rows_above).min(window.len().saturating_sub(1));
                let max_sub = if window.len() == 0 {
                    0
                } else {
                    heights.height(top_row).saturating_sub(1)
                };

                DiffScroll {
                    row: top_row,
                    sub_row: sub_row.min(max_sub),
                }
            }
        };

        let next = shifted.clamp(window.len(), height, |index| heights.height(index));

        self.scrolls.set_diff_scroll(next);
    }
}

/// The node of the diff pane that keeps its row, as [`App::anchor`] finds it before the tree and the layouts
/// change, with its position relative to the top of the viewport.
pub struct Anchor(Option<(AnchorNode, AnchorOffset)>);

/// Where the anchored node sits relative to the top of the diff pane.
enum AnchorOffset {
    /// The node starts on screen, `screen_row` visual rows below the top of the pane.
    ScreenRow(u32),

    /// The top of the pane is inside the anchored node, `rows_above` logical rows and `sub_row` visual sub-rows into
    /// it. Keeping `sub_row` separate prevents unwrapping or widening a line from overflowing into later logical rows.
    Inside { rows_above: u32, sub_row: u16 },
}

/// The node of the diff pane that keeps its row.
enum AnchorNode {
    /// The position, or where the selection lands when its node is gone.
    Position,

    /// The node at the top row, by its path, or the nearest one to it.
    Top(Vec<Step<HunkId>>),
}
