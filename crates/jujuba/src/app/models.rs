//! What the app shows, as plain data that the view draws and the tests check.
//!
//! The app owns what a pane shows and where, which is the identity, the text, the counts and the state of each line,
//! and the view owns only how it looks. So every pane is a [`PaneModel`], whose lines carry what they are and how the
//! selection holds them. A line is built only when it is asked for, so a frame costs time in proportion to the lines
//! in view. Each model is made from the [`App`](crate::App) with its constructor, such as [`StackPane::new`].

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
