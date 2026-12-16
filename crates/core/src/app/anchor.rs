//! Keeps what the diff pane shows on its screen rows when a reload adds or removes rows above it, such as lines that
//! the agent prepends to the shown file: the pane keeps the position on its row while it shows the position, and
//! otherwise the node at its top row. Together with [`crate::view::Hold`] and the field layout in [`crate::view`],
//! this keeps the screen from jumping across live reloads.

use jujuba_model::HunkId;
use jujuba_outline::Step;

use crate::app::{App, Pane};

impl App {
    /// What the diff pane shows now, which [`keep_anchor`](Self::keep_anchor) keeps on its row.
    pub(super) fn anchor(&self) -> Anchor {
        let height = self.diff_body_height();
        let document = self.document();
        // The diff pane counts its rows through the rows of its window.
        let window = self.diff_window();
        let scroll = self.scrolls.first(Pane::Diff);
        let position = window.index(document.layout.rows_of(self.position().node()).start);
        let node = if (scroll..scroll + height).contains(&position) {
            Some((AnchorNode::Position, position))
        } else {
            document.node_at_row(window.row(scroll)).map(|node| {
                (
                    AnchorNode::Top(Step::path(node).collect()),
                    window.index(document.layout.rows_of(node).start),
                )
            })
        };

        Anchor(node.map(|(node, row)| (node, i64::from(row) - i64::from(scroll))))
    }

    /// Scrolls the diff pane so that what `anchor` found shows on the same row, as far as the pane's rows go.
    pub(super) fn keep_anchor(&mut self, Anchor(anchor): Anchor) {
        let Some((node, offset)) = anchor else {
            return;
        };

        let height = self.diff_body_height();
        let document = self.document();
        let window = self.diff_window();
        let row = match &node {
            AnchorNode::Position => document.layout.rows_of(self.position().node()).start,
            AnchorNode::Top(path) => document.layout.rows_of(document.tree.find(path)).start,
        };

        let last = window.len().saturating_sub(height);
        let scroll = (i64::from(window.index(row)) - offset).clamp(0, i64::from(last));
        *self.scrolls.first_mut(Pane::Diff) = u32::try_from(scroll).unwrap_or(last);
    }
}

/// The node of the diff pane that keeps its row, as [`App::anchor`] finds it before the tree and the layouts
/// change, with its row on the screen, counted from the pane's first row.
pub(super) struct Anchor(Option<(AnchorNode, i64)>);

/// The node of the diff pane that keeps its row.
enum AnchorNode {
    /// The position, or where the selection lands when its node is gone.
    Position,

    /// The node at the top row, by its path, or the nearest one to it.
    Top(Vec<Step<HunkId>>),
}
