//! Domain models that [`crate::app`] exposes as plain data for [`crate::view`] and tests.
//!
//! This module holds only domain-level projections of application state: [`SelectionModel`], `CommentModel`,
//! `SearchModel`, and [`ListModel`]. Visual pane projections ([`crate::view::panes::PaneModel`], stack/files/diff pane
//! lines, and list panel rows/columns) live in [`crate::view`].

#[cfg(test)]
pub(crate) use self::{comment::CommentModel, search::SearchModel};
pub(crate) use self::{
    list::ListModel,
    search::SearchTarget,
    selection::{PathStep, SelectionModel},
};

#[cfg(test)]
mod comment;
mod list;
mod search;
mod selection;
