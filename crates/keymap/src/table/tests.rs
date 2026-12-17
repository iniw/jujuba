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
                    available: true,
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
        Binding::new(Key::char('h'), &[Action::Parent]),
        Binding::new(Key::char('j'), &[Action::Previous]),
    ];

    let rows = MenuRow::rows(&bindings, |action| {
        !matches!(action, Action::OpenFolder | Action::Close | Action::Parent)
    });

    let rows = rows
        .iter()
        .map(|row| (row.keys.iter().join(", "), row.action, row.available))
        .collect_vec();
    assert_eq!(
        rows,
        [
            ("j, down".to_owned(), Action::Next, true),
            ("enter".to_owned(), Action::GoToItems, true),
            ("esc".to_owned(), Action::Leave, true),
            ("k".to_owned(), Action::Previous, true),
            ("h".to_owned(), Action::Parent, false),
        ]
    );
}

/// Every table's categorized sections have distinct headings (so consecutive grouping never splits one category into
/// repeated headers).
#[test]
fn table_sections_never_repeat_headings() {
    for table in Table::iter() {
        let titles = table
            .sections(|_| true)
            .into_iter()
            .filter_map(|section| section.title)
            .collect_vec();
        assert!(
            titles.iter().all_unique(),
            "{table:?} produced duplicate section headings: {titles:?}"
        );
    }

    let view_titles = Table::View
        .sections(|_| true)
        .into_iter()
        .map(|section| section.title)
        .collect_vec();
    assert_eq!(
        view_titles,
        [Some("Scroll"), Some("Move"), Some("Align selection"), Some("General")]
    );
}
