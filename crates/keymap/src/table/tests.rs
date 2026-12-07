use crossterm::event::KeyCode;
use itertools::Itertools as _;
use strum::IntoEnumIterator;

use super::{Binding, MenuRow};
use crate::{Action, Key, Table};

/// `MenuRow::label` panics for an action without a label.
#[test]
fn every_bound_action_has_a_label() {
    for table in Table::iter() {
        for binding in table.bindings() {
            for &action in binding.actions {
                MenuRow {
                    keys: Vec::new(),
                    action,
                }
                .label();
            }
        }
    }
}

/// A menu has a row per action with all its keys, in the order of the bindings. A key has the row of the first of its
/// actions that applies, and of its first binding that has one, as the keys look it up.
#[test]
fn the_rows_list_each_action_with_its_keys() {
    let bindings = [
        Binding::new(Key::char('j'), &[Action::Next]),
        Binding::new(Key::plain(KeyCode::Enter), &[Action::OpenFolder, Action::GoToItems]),
        Binding::new(Key::plain(KeyCode::Esc), &[Action::Close]),
        Binding::new(Key::plain(KeyCode::Down), &[Action::Next]),
        Binding::new(Key::plain(KeyCode::Esc), &[Action::Leave]),
        Binding::new(Key::char('k'), &[Action::Previous]),
        Binding::new(Key::char('j'), &[Action::Previous]),
    ];

    let rows = MenuRow::rows(&bindings, |action| {
        !matches!(action, Action::OpenFolder | Action::Close)
    });

    let rows = rows
        .iter()
        .map(|row| (row.keys.iter().join(", "), row.action))
        .collect_vec();
    assert_eq!(
        rows,
        [
            ("j, down".to_owned(), Action::Next),
            ("enter".to_owned(), Action::GoToItems),
            ("esc".to_owned(), Action::Leave),
            ("k".to_owned(), Action::Previous),
        ]
    );
}
