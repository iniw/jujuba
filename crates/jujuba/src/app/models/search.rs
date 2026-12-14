//! The last search.

use diff::RowKind;
use model::RepoPath;

use crate::{
    app::{App, ListItem, SearchMatch, SearchQuery, Source},
    commits::Entry,
};

/// The last search, whose matches the search list lists.
#[derive(Clone, Copy)]
pub struct SearchModel<'a> {
    #[cfg(test)]
    app: &'a App,

    pub query: &'a SearchQuery,

    /// The matches that the search found so far, in the order of the search list.
    pub matches: &'a [SearchMatch],
}

impl<'a> SearchModel<'a> {
    /// The last search of `app`, if the user searched.
    pub fn last(app: &'a App) -> Option<Self> {
        Some(Self {
            #[cfg(test)]
            app,
            query: app.search_query()?,
            matches: app.search_matches(),
        })
    }

    /// Whether the search stopped at its match limit.
    #[cfg(test)]
    pub(crate) fn is_truncated(&self) -> bool {
        self.app.search_is_truncated()
    }

    /// What `found` points to in the search's scope, if its source is still available.
    #[cfg(test)]
    pub(crate) fn resolve(&self, found: &SearchMatch) -> Option<SearchTarget<'a>> {
        SearchTarget::resolve(self.app, found)
    }

    /// The resolved targets of [`matches`](Self::matches), in order.
    #[cfg(test)]
    pub(crate) fn targets(&self) -> impl Iterator<Item = SearchTarget<'a>> + '_ {
        self.matches.iter().filter_map(|found| self.resolve(found))
    }
}

/// What a match of a search points to, in the search's document or list.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SearchTarget<'a> {
    /// A match inside a row of another list.
    ListItem(&'a ListItem),

    /// A line of a commit's description.
    Description {
        /// Index of the commit within the search's document.
        commit: usize,

        text: &'a str,
    },

    /// A file path.
    Path {
        /// Index of the commit within the search's document.
        commit: usize,

        path: &'a RepoPath,
    },

    /// A folder path.
    Folder {
        /// Index of the commit within the search's document.
        commit: usize,

        path: &'a RepoPath,
    },

    /// A line of a file's diff.
    Diff {
        /// Index of the commit within the search's document.
        commit: usize,

        path: &'a RepoPath,

        /// The diff row's kind and text when the search's document still holds the matched file and its diff text is
        /// loaded.
        row: Option<(RowKind, &'a str)>,
    },
}

impl<'a> SearchTarget<'a> {
    /// Resolves `found` in `app`'s last search, returning `None` if the match's source is gone.
    pub(crate) fn resolve(app: &'a App, found: &SearchMatch) -> Option<Self> {
        match app.match_source(found)? {
            Source::Item { item, .. } => Some(Self::ListItem(item)),
            Source::Description { entry, text } => Some(Self::Description {
                commit: entry.commit as usize,
                text: text.lines().nth(found.line as usize).unwrap_or_default(),
            }),
            Source::Path { entry, path } => Some(Self::Path {
                commit: entry.commit as usize,
                path,
            }),
            Source::Folder { commit, key } => Some(Self::Folder {
                commit: *commit as usize,
                path: key,
            }),
            Source::Diff { entry, key, path } => {
                let row = app
                    .search_document()
                    .and_then(|document| document.commits.get(entry.commit as usize))
                    .and_then(|model| match model.entry(entry.entry? as usize)? {
                        Entry::File(file) if file.path == *path && file.shown_key() == key => Some(file),
                        _ => None,
                    })
                    .and_then(|file| file.full.as_ref()?.text.as_ref())
                    .and_then(|text| text.diff.hunk(found.hunk as usize)?.row(found.line as usize))
                    .map(|row| (row.kind, row.text));

                Some(Self::Diff {
                    commit: entry.commit as usize,
                    path,
                    row,
                })
            }
        }
    }
}
