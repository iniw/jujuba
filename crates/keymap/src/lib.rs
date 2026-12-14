//! jujuba's keymaps: a [`Table`] of [`Binding`]s for each mode, which say what [`Action`]s each key means there, and
//! the app says which actions apply in its state. The [`ModeStack`] holds the open modes, with what the app keeps of
//! each, and looks key events up in their tables. The app draws the panels of the menus, among them the `?` menu of
//! every key, and the hints in the headers of the text inputs from the same tables and the same answers, so they show
//! exactly what the keys do.

pub use action::{Action, Alignment, Group, VerticalDirection};
pub use key::Key;
pub use modes::{Focus, Input, ListKind, Menu, Mode, ModeStack, Overlay, Picker, Pressed, TextInput};
pub use table::{Binding, MenuRow, MenuSection, Table};

mod action;
mod key;
mod modes;
mod table;
