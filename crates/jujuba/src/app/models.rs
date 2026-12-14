//! What the app shows, as plain data that [`crate::view::draw`] renders and [`crate::tests`] checks.
//!
//! This module is the data boundary of jujuba's UI-as-data architecture (see [`crate::app`] and [`crate::view`]). The
//! app owns what a pane shows and where: the identity, text, counts and state of each line. The view owns only layout,
//! glyphs, styles and labels. Every pane is exposed as a [`PaneModel`], whose lines carry what they are and how the
//! selection holds them.
//!
//! A line is built only when it is asked for, so a frame costs time in proportion to the visible rows rather than the
//! size of the stack, commit or diff. Behaviour tests in [`crate::tests`] assert on these models directly so visual
//! changes update snapshots without breaking behaviour tests. Each model is made from the [`App`](crate::App) with its
//! constructor, such as [`StackPane::new`].

#[cfg(test)]
pub(crate) use self::search::SearchTarget;
pub(crate) use self::pane::CHANGE_ID_LEN;
pub use self::{
    comment::CommentModel,
    diff::{
        DiffBody, DiffHeader, DiffItem, DiffLine, DiffPane, DiffSide, DiffText, EndingNote, FileLabel, RowSides,
        SelectedTokens, Shown, SideLine,
    },
    files::{FilesHeader, FilesLine, FilesPane, FilesRow, ShownCommits},
    list::{Columns, ListCell, ListHeader, ListLine, ListPanel, ListPart, ListRow, ListText},
    pane::{ChangeLabel, PaneComment, PaneFrame, PaneModel, Piece, RowState},
    search::SearchModel,
    selection::{Path, PathStep, SelectionModel},
    stack::{RangeLabel, StackHeader, StackLine, StackPane},
};

mod comment;
mod diff;
mod files;
mod list;
mod pane;
mod search;
mod selection;
mod stack;
