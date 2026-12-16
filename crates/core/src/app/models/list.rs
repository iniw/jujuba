//! The open list, or else the last list that was open, as plain domain data.

#[cfg(test)]
use std::ops::Range;

use jujuba_keymap::ListKind;

#[cfg(test)]
use crate::app::ListItem;
use crate::app::{App, PanelList, SearchQuery};

/// What list the list panel currently represents, as plain domain data.
pub struct ListModel<'a> {
    list: PanelList<'a>,

    pub kind: ListKind,

    /// The index of the item that the list is on, or was left on, or `None` without items.
    pub head: Option<usize>,

    /// Whether the list is open, rather than the last list that was open.
    pub is_open: bool,

    /// The query of the last search, in the search list.
    pub query: Option<&'a SearchQuery>,

    /// The position and total number of matches in the search list, or `searching…` while a search takes a while.
    /// A `+` after the total means the search reached its limit.
    pub search_place: Option<String>,
}

impl<'a> ListModel<'a> {
    /// The list currently represented by the list panel in `app`.
    pub fn new(app: &'a App) -> Self {
        let list = app.panel_list();
        let is_search = list.kind == ListKind::Search;

        Self {
            kind: list.kind,
            head: list.head,
            is_open: list.selected.is_some(),
            query: app.search_query().filter(|_| is_search),
            search_place: app.search_place(list.head).filter(|_| is_search),
            list,
        }
    }

    pub(crate) fn panel_list(&self) -> &PanelList<'a> {
        &self.list
    }

    /// The number of items in the list.
    pub fn len(&self) -> usize {
        self.list.items.len()
    }

    /// Whether the list has no items.
    pub fn is_empty(&self) -> bool {
        self.list.items.is_empty()
    }

    /// The item at `index`.
    #[cfg(test)]
    pub(crate) fn item(&self, index: usize) -> Option<ListItem> {
        self.list.items.get(index)
    }

    /// All items of the list, in order.
    #[cfg(test)]
    pub(crate) fn items(&self) -> impl Iterator<Item = ListItem> + '_ {
        (0..self.list.items.len()).filter_map(|index| self.list.items.get(index))
    }

    /// The indices of the items selected by the open list, or `None` when the list is closed or empty.
    #[cfg(test)]
    pub(crate) fn selected(&self) -> Option<Range<usize>> {
        self.list.selected.clone().filter(|range| !range.is_empty())
    }
}
