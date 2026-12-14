//! jujuba's keymaps: a [`Table`] of [`Binding`]s for each mode, which say what [`Action`]s each key means there, and
//! the app says which actions apply in its state.
//!
//! # Consistent interactions
//!
//! The keymap prefers a consistent interaction model over shortcuts that save a keystroke at the cost of a special
//! case. A key means the same thing at every level of the review tree and in every pane where it applies. Related keys
//! follow one rule: movements, selection extension, review marks, comments and scrolling all reuse the same
//! [`Action`]s across panes or lists rather than inventing per-pane bindings.
//!
//! Paired actions are also meant to be reversible: an action followed by its opposite returns to the prior state,
//! except for scroll offset or when the first action changed nothing. Stepping down then back up a level, extending
//! then collapsing a selection, opening then closing a menu or list, or marking then undoing should all leave the user
//! where they started.
//!
//! # Single source of truth for help and lookup
//!
//! The [`ModeStack`] holds the open modes, along with what the app keeps of each, looking key events up in their
//! [`Table`]s. Menus (including the `?` menu of every key) and the hints in text-input headers are drawn from those
//! same tables using the same availability predicate, so the displayed bindings always match what the keys actually
//! do.

pub use action::{Action, Alignment, Group, VerticalDirection};
pub use key::Key;
pub use modes::{Focus, Input, ListKind, Menu, Mode, ModeStack, Overlay, Picker, Pressed, TextInput};
pub use table::{Binding, MenuRow, MenuSection, Table};

mod action;
mod key;
mod modes;
mod table;
