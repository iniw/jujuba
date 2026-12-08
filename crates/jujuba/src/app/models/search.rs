//! The last search.

use crate::app::{App, SearchMatch, SearchQuery};

/// The last search, whose matches the search list lists.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SearchModel<'a> {
    pub query: &'a SearchQuery,

    /// The matches that the search found so far, in the order of the search list.
    pub matches: &'a [SearchMatch],
}

impl<'a> SearchModel<'a> {
    /// The last search of `app`, if the user searched.
    pub fn last(app: &'a App) -> Option<Self> {
        Some(Self {
            query: app.search_query()?,
            matches: app.search_matches(),
        })
    }
}
