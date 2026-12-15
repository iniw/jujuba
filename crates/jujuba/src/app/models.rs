//! Domain models that [`crate::app`] exposes as plain data for [`crate::view`] and [`crate::tests`].
//!
//! This module holds only domain-level projections of application state: [`SelectionModel`], [`CommentModel`],
//! [`SearchModel`], and [`ListModel`]. Visual pane projections ([`crate::view::panes::PaneModel`], stack/files/diff
//! pane lines, and list panel rows/columns) live in [`crate::view`].

pub(crate) use self::search::SearchTarget;
pub use self::{
    comment::CommentModel,
    list::ListModel,
    search::SearchModel,
    selection::{Path, PathStep, SelectionModel},
};

mod comment;
mod list;
mod search;
mod selection;
