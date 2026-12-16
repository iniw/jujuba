//! Search: the matches of a query in what the focused pane shows. In the stack pane it looks through the descriptions
//! of the commits, in the files pane through the paths of the files and folders that the pane lists, in the diff pane
//! through the lines of the entries that the files pane selects, and in the list panel through the rows of the open
//! list (or the current search's scope when the search list itself is open). What it looks through is fixed when the
//! search starts, as an expression that follows reloads, as the selection's range does. A query matches fuzzily,
//! ranked as fzf ranks its matches, or as a regex.
//!
//! A worker in [`crate::runtime`] finds the matches as the user types and sends them as it finds them, keeping search
//! off the UI thread. The search prompt shows how many matches there are, and the panes highlight them. Pressing
//! `enter` opens the search list (see [`super::lists`]) at the best-ranked match of a fuzzy query, or at the first
//! match at or after the focus of a regex. Moving through that list updates the one [`Selection`] directly so moving
//! is showing, and the panes keep highlighting the matches while it is the open list. `/` starts a new search, and
//! `s/` continues the last one at the match that its list was left on.

use std::{
    cmp,
    collections::{HashMap, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    mem,
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use crossterm::event::{KeyCode, KeyEvent};
use itertools::Either;
use jujuba_diff::RowKind;
use jujuba_keymap::ListKind;
use jujuba_model::{ChangeId, HunkId, RepoPath};
use jujuba_outline::{Folds, Level, Node, Part, SelectionKeys, Step};
use jujuba_repo::EntryId;
use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
use ratatui_textarea::TextArea;
use regex::{Regex, RegexBuilder};
use regex_syntax::ast::{self, Ast};

use crate::{
    app::{
        App, Comments, CommitRange, Depth, Document, DocumentKey, Effect, Inside, Keys, ListSearchFields, Nodes,
        OverlayState, Selection,
        lists::{ItemKey, ListItem, ListItems, ListPlace},
        notice::Warning,
        stack::StackModel,
    },
    commits::{DescriptionLines, DiffKey, Entry, Revision},
};

/// How a search matches its query.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, strum::Display)]
#[strum(serialize_all = "lowercase")]
pub enum SearchKind {
    #[default]
    Regex,

    /// The characters of the query in order, ranked higher where they follow each other and start words.
    Fuzzy,
}

/// A query, and how it matches, as the history keeps it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchQuery {
    pub text: String,
    pub kind: SearchKind,
}

/// The pattern of a query that a worker matches: the text of a fuzzy query, or a compiled regex.
#[derive(Clone, Debug)]
pub(crate) enum SearchPattern {
    Fuzzy(String),
    Regex(Regex),
}

impl SearchPattern {
    /// The pattern of `query`, `None` when the query has nothing to match, such as a query of only spaces, or the error
    /// of a regex that doesn't compile. Both kinds ignore case unless the query has an upper-case letter, as smart case
    /// in editors does, and the letters of a regex's escapes, such as `\W`, don't count. A regex matches within one
    /// line, so `^` and `$` match at the start and the end of each line.
    pub(crate) fn new(query: &SearchQuery) -> Result<Option<Self>, regex::Error> {
        match query.kind {
            SearchKind::Fuzzy if fuzzy_pattern(&query.text).atoms.is_empty() => Ok(None),
            SearchKind::Fuzzy => Ok(Some(Self::Fuzzy(query.text.clone()))),
            SearchKind::Regex if query.text.is_empty() => Ok(None),
            SearchKind::Regex => RegexBuilder::new(&query.text)
                .case_insensitive(!has_upper_case_literal(&query.text))
                .multi_line(true)
                .build()
                .map(|regex| Some(Self::Regex(regex))),
        }
    }
}

/// The fuzzy pattern of `text`, as the search and the pickers match it: every character is literal, and each word
/// matches on its own, with smart case.
pub(crate) fn fuzzy_pattern(text: &str) -> Pattern {
    Pattern::new(text, CaseMatching::Smart, Normalization::Smart, AtomKind::Fuzzy)
}

/// The queries that the user searched, oldest first, and the one that the search prompt shows while the user steps
/// through them.
#[derive(Default)]
pub(crate) struct SearchHistory {
    queries: Vec<SearchQuery>,

    /// The index of the query that the prompt shows, or `None` while the prompt shows a query that isn't from the
    /// history.
    shown: Option<usize>,
}

impl SearchHistory {
    /// Adds `query` as the newest query, and drops an earlier copy of it and the oldest beyond [`MAX_HISTORY`].
    fn add(&mut self, query: &SearchQuery) {
        self.queries.retain(|earlier| earlier != query);
        self.queries.push(query.clone());
        let excess = self.queries.len().saturating_sub(MAX_HISTORY);
        self.queries.drain(..excess);
    }

    /// The rest of the newest query of the kind `kind` that starts with `text` and is longer.
    fn completion(&self, text: &str, kind: SearchKind) -> Option<&str> {
        self.queries
            .iter()
            .rev()
            .filter(|query| query.kind == kind)
            .find_map(|query| query.text.strip_prefix(text).filter(|rest| !rest.is_empty()))
    }
}

/// What a search looks through: what the pane where it started shows, as an expression that follows reloads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SearchScope {
    /// The descriptions of the stack's commits, which the stack pane lists. A match leads to its commit.
    Stack,

    /// The paths of the files and folders that the files pane lists for the range, or for the version `version` of
    /// its commit. A match leads to its file or folder.
    Files {
        range: CommitRange,
        version: Option<EntryId>,
    },

    /// The lines of the entries of the range, or of the version `version` of its commit, that the files pane selects,
    /// which the diff pane shows: those that `entries` names by their keys in the range's document, or every entry. A
    /// match leads to its line.
    Diff {
        range: CommitRange,
        version: Option<EntryId>,
        entries: Option<SelectionKeys<HunkId>>,
    },

    /// The rows of the list of this kind, as the list panel shows them. A match leads to what its item selects.
    List(ListKind),
}

impl SearchScope {
    /// The name of the pane whose content the search looks through, as its header names it.
    pub(crate) fn pane(&self) -> &'static str {
        match self {
            Self::Stack => "Stack",
            Self::Files { .. } => "Files",
            Self::Diff { .. } => "Diff",
            Self::List(ListKind::Comments) => "Comments",
            Self::List(ListKind::Unreviewed) => "Unreviewed",
            Self::List(ListKind::Search) => "Search",
        }
    }

    /// The selection of the commits of the range that the search looks through, in its version, if it looks through
    /// a range's document.
    fn range_selection(&self) -> Option<Selection> {
        match self {
            Self::Files { range, version } | Self::Diff { range, version, .. } => {
                Some(Selection::new(range.clone(), version.clone(), None, Depth::Stack))
            }
            Self::Stack | Self::List(_) => None,
        }
    }
}

/// A text that a search looks through, and what its matches lead to.
#[derive(Debug, Hash)]
pub(crate) enum Source {
    /// The lines of the description of the entry `entry`, a node of the search's document.
    Description { entry: NodeRef, text: Arc<str> },

    /// The path of the file of the entry `entry`.
    Path { entry: NodeRef, path: RepoPath },

    /// The path of a directory: the folder of the directory `key` in the commit at `commit` of the search's document.
    Folder { commit: u32, key: RepoPath },

    /// The rows of the diff of the versions `key` of the file of the entry `entry`.
    Diff {
        entry: NodeRef,
        key: DiffKey,
        path: RepoPath,
    },

    /// The row of a list's item, as the list panel shows it.
    Item { item: ListItem, text: Arc<str> },
}

impl Source {
    /// What the row of `found`, a match in the source, shows, by which the view finds its matches.
    fn highlighted(&self, found: &SearchMatch) -> Option<Highlighted> {
        Some(match self {
            Self::Description { entry, .. } => {
                Highlighted::Node(NodeRef::line(entry.commit, entry.entry?, 0, found.line))
            }
            Self::Path { entry, .. } => Highlighted::Node(*entry),
            Self::Folder { commit, key } => Highlighted::Folder(*commit, key.clone()),
            Self::Diff { entry, .. } => {
                Highlighted::Node(NodeRef::line(entry.commit, entry.entry?, found.hunk, found.line))
            }
            Self::Item { .. } => Highlighted::Item(found.source),
        })
    }

    /// The text of a source of one line, or `None` for the lines of a description or a diff.
    pub(crate) fn line(&self) -> Option<std::borrow::Cow<'_, str>> {
        match self {
            Self::Path { path, .. } => Some(path.as_ref().into()),
            Self::Folder { key, .. } => Some(format!("{key}/").into()),
            Self::Item { text, .. } => Some(text.as_ref().into()),
            Self::Description { .. } | Self::Diff { .. } => None,
        }
    }
}

/// A search: the last one, whose matches the search list lists, or the one of the query that the prompt shows.
pub(crate) struct Search {
    query: SearchQuery,
    scope: SearchScope,

    /// The sources that the matches are in.
    sources: Sources,

    /// The sources of the request that the worker searches, which replace `sources` when its matches arrive.
    pending: Option<Sources>,

    /// The fingerprint of the sources of the last request, which tells when they changed, or `None` until the search's
    /// document is ready.
    fingerprint: Option<u64>,

    /// The ID of the request of the matches, which tells its result from earlier ones.
    request: u64,
    cancel: Arc<AtomicBool>,

    /// Whether the worker sent all the matches.
    is_done: bool,

    /// When the search started, so that the prompt says that it is searching only once it takes a while.
    started: Instant,

    /// The matches that the worker sent last, in `sources`.
    results: SearchResults,

    /// Prefix sum of markable comment matches when `scope == SearchScope::List(ListKind::Comments)`, so `mark_scope`
    /// checks any selection range in O(1).
    markable_prefix: Vec<usize>,

    /// The revision of the matches, which changes when the worker sends new ones.
    revision: Revision,

    /// Where the search list goes once the worker finds them all, or `None` when the list stays at its place.
    destination: Option<Destination>,
}

impl Search {
    /// Takes `results`, the matches that the worker found so far, and whether it found all of them, `done`. The first
    /// results of a request replace the matches of the search before it.
    fn take_results(&mut self, results: SearchResults, done: bool, comments: &Comments) {
        if let Some(pending) = self.pending.take() {
            self.sources = pending;
        }

        self.is_done = done;
        self.results = results;
        self.markable_prefix.clear();
        if self.scope == SearchScope::List(ListKind::Comments) {
            self.markable_prefix.reserve(self.results.matches.len() + 1);
            let mut markable = 0;
            self.markable_prefix.push(0);
            for found in &self.results.matches {
                let is_markable = self
                    .sources
                    .texts
                    .get(found.source as usize)
                    .and_then(|source| match source {
                        Source::Item { item, .. } => item.comment(),
                        _ => None,
                    })
                    .and_then(|id| comments.get(id))
                    .is_some_and(Comments::is_markable);
                if is_markable {
                    markable += 1;
                }
                self.markable_prefix.push(markable);
            }
        }
        self.revision = Revision::next();
    }

    /// The progress of this search at `now`.
    fn progress(&self, now: Instant) -> SearchProgress<'_> {
        SearchProgress {
            matches: &self.results.matches,
            is_done: self.is_done,
            is_slow: !self.is_done && now - self.started >= SEARCHING_DELAY,
            is_truncated: self.results.is_truncated,
        }
    }

    /// What the preview search knows about its query at `now`.
    fn preview_status(&self, now: Instant) -> PreviewStatus<'_> {
        PreviewStatus::Search {
            progress: self.progress(now),
            has_sources: self.fingerprint.is_some(),
        }
    }
}

impl Drop for Search {
    /// Stops the worker's search, whose matches nobody needs once the search is gone.
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// The place of a match, or of a node such as the focus: the path to its node, whose keys outlast a reload, and the
/// byte where the match starts in the node's text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MatchPlace {
    path: Vec<Step<HunkId>>,
    start: u32,
}

/// A node of a document's tree, by the indices of the nodes on its path below the root, as far as the node goes: a
/// commit, an entry, a hunk and a line. A description has one hunk, at index 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NodeRef {
    pub(crate) commit: u32,
    pub(crate) entry: Option<u32>,
    pub(crate) hunk: Option<u32>,
    pub(crate) line: Option<u32>,
}

impl NodeRef {
    /// The line at `line` of the hunk `hunk` of the entry `entry`.
    pub(crate) fn line(commit: u32, entry: u32, hunk: u32, line: u32) -> Self {
        Self {
            commit,
            entry: Some(entry),
            hunk: Some(hunk),
            line: Some(line),
        }
    }

    /// The entry at `entry` of the commit at `commit`.
    pub(crate) fn entry(commit: u32, entry: u32) -> Self {
        Self {
            commit,
            entry: Some(entry),
            hunk: None,
            line: None,
        }
    }
}

/// A match of a query in a source of a search.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SearchMatch {
    /// The index of the source among the search's sources.
    pub(crate) source: u32,

    /// The hunk and the row of the match in a diff, or the line of a description, or 0 in a text of one line.
    pub(crate) hunk: u32,
    pub(crate) line: u32,

    /// The bytes of the line that the match covers, in order: one range for each match of a regex, and the runs of the
    /// matched characters for a fuzzy query.
    pub(crate) ranges: Arc<[Range<u32>]>,

    /// The rank of the match, higher for a better fuzzy match, and 0 for a regex.
    pub(crate) score: u32,
}

/// The commit or range of commits that a [`SearchTarget`] belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchCommit<'a> {
    /// A single commit.
    One(&'a ChangeId),

    /// A combined range of commits from `oldest` to `newest`.
    Range { oldest: &'a ChangeId, newest: &'a ChangeId },
}

/// What a match of a search points to, in the search's document or list.
#[derive(Clone, Debug, PartialEq)]
pub enum SearchTarget<'a> {
    /// A match inside a row of another list.
    ListItem(&'a ListItem),

    /// A line of a commit's description.
    Description {
        commit: Option<SearchCommit<'a>>,
        text: &'a str,
    },

    /// A file path.
    Path {
        commit: Option<SearchCommit<'a>>,
        path: &'a RepoPath,
    },

    /// A folder path.
    Folder {
        commit: Option<SearchCommit<'a>>,
        path: &'a RepoPath,
    },

    /// A line of a file's diff.
    Diff {
        commit: Option<SearchCommit<'a>>,
        path: &'a RepoPath,

        /// The diff row's kind and text when the search's document still holds the matched file and its diff text is
        /// loaded.
        row: Option<(RowKind, &'a str)>,
    },
}

impl<'a> SearchTarget<'a> {
    /// Resolves `found` in `app`'s last search, returning `None` if the match's source is gone.
    pub fn resolve(app: &'a App, found: &SearchMatch) -> Option<Self> {
        let document = app.search_document();
        // A match names its commit by its index, and the matches before a reload stay until the new ones arrive, so
        // the document may have no commit at the index.
        let commit_of = |index: usize| {
            let model = document?.commits.get(index)?;

            Some(match model.changes() {
                [newest, .., oldest] => SearchCommit::Range { oldest, newest },
                _ => SearchCommit::One(&model.change),
            })
        };

        match app.match_source(found)? {
            Source::Item { item, .. } => Some(Self::ListItem(item)),
            Source::Description { entry, text } => Some(Self::Description {
                commit: commit_of(entry.commit as usize),
                text: text.lines().nth(found.line as usize).unwrap_or_default(),
            }),
            Source::Path { entry, path } => Some(Self::Path {
                commit: commit_of(entry.commit as usize),
                path,
            }),
            Source::Folder { commit, key } => Some(Self::Folder {
                commit: commit_of(*commit as usize),
                path: key,
            }),
            Source::Diff { entry, key, path } => {
                let commit = entry.commit as usize;
                let row = document
                    .and_then(|document| document.commits.get(commit))
                    .and_then(|model| match model.entry(entry.entry? as usize)? {
                        Entry::File(file) if file.path == *path && file.shown_key() == key => Some(file),
                        _ => None,
                    })
                    .and_then(|file| file.full.as_ref()?.text.as_ref())
                    .and_then(|text| text.diff.hunk(found.hunk as usize)?.row(found.line as usize))
                    .map(|row| (row.kind, row.text));

                Some(Self::Diff {
                    commit: commit_of(commit),
                    path,
                    row,
                })
            }
        }
    }
}

/// The matches that a worker found so far for a search, as the app keeps them, so that the worker builds them and the
/// app only takes them.
#[derive(Debug, Default)]
pub struct SearchResults {
    /// The matches, in order, which the search list lists: one per row, or one per commit for the descriptions.
    matches: Vec<SearchMatch>,

    /// The match on each node, folder or item, which the view looks up for every row that it draws.
    highlights: HashMap<Highlighted, SearchMatch>,

    /// Whether the search has more matches than it keeps.
    is_truncated: bool,
}

impl SearchResults {
    /// The results of `found`, the first matches of a search in `sources`, at most [`MAX_MATCHES`], in the order of the
    /// sources. The list has one item per row that the matches are on, or per source with the best rank of its matches
    /// if `one_item_per_source`. `is_truncated` says that the search found more matches.
    pub(crate) fn new(
        sources: &[Source],
        found: &[SearchMatch],
        one_item_per_source: bool,
        is_truncated: bool,
    ) -> Self {
        let highlights = found
            .iter()
            .filter_map(|found| {
                let highlighted = sources.get(found.source as usize)?.highlighted(found)?;

                Some((highlighted, found.clone()))
            })
            .collect();
        let mut matches = found.to_vec();

        if one_item_per_source {
            matches.dedup_by(|next, first| {
                let is_same_source = first.source == next.source;

                if is_same_source {
                    first.score = first.score.max(next.score);
                }

                is_same_source
            });
        }

        Self {
            matches,
            highlights,
            is_truncated,
        }
    }
}

/// A match in a line: the bytes that it covers and its rank, as in [`SearchMatch`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TextMatch {
    pub(crate) ranges: Vec<Range<u32>>,
    pub(crate) score: u32,
}

/// The text that a pane draws, for [`App::matches_on`], which shows the matches only if they were found in it.
#[derive(Clone, Copy)]
pub(crate) enum MatchText<'a> {
    Description(&'a str),
    File(&'a DiffKey),
    Path(&'a RepoPath),
}

/// A request to find `pattern` in `sources`, ranking the starts of path components higher if `paths`.
#[derive(Debug)]
pub(crate) struct SearchRequest {
    pub(crate) id: u64,
    pub(crate) pattern: SearchPattern,
    pub(crate) paths: bool,

    /// Whether the search list has one item per source, rather than one per row.
    pub(crate) one_item_per_source: bool,

    pub(crate) sources: Arc<[Source]>,
    pub(crate) cancel: Arc<AtomicBool>,
}

/// The search prompt: the query that the user types, how it matches, and the search of the query.
pub(crate) struct SearchPrompt {
    pub(crate) query: TextArea<'static>,
    pub(crate) kind: SearchKind,
    preview: Preview,
}

/// What a search preview knows about its query at a given instant.
#[derive(Debug)]
pub enum PreviewStatus<'a> {
    /// The prompt has no query yet.
    Idle,

    /// The regex failed to compile, with the short reason.
    Invalid(String),

    /// A preview search is running or finished.
    Search {
        progress: SearchProgress<'a>,

        /// Whether the scope has finished building its searchable sources.
        has_sources: bool,
    },
}

/// The state of a search's results at a given instant.
#[derive(Clone, Copy, Debug)]
pub struct SearchProgress<'a> {
    pub matches: &'a [SearchMatch],
    pub is_done: bool,

    /// Whether the search has run past [`SEARCHING_DELAY`] without finishing.
    pub is_slow: bool,

    /// Whether the search stopped at its match limit.
    pub is_truncated: bool,
}

impl SearchPrompt {
    /// What the search of the prompt looks through.
    pub fn scope(&self) -> &SearchScope {
        match &self.preview {
            Preview::Idle(scope) | Preview::Invalid { scope, .. } => scope,
            Preview::Search(search) => &search.scope,
        }
    }

    /// What the prompt knows about its query at `now`.
    pub fn status(&self, now: Instant) -> PreviewStatus<'_> {
        match &self.preview {
            Preview::Idle(_) => PreviewStatus::Idle,
            Preview::Invalid { error, .. } => {
                // The error's message spans several lines, which end with the reason, as in `error: unclosed group`.
                let message = error.to_string();
                let reason = message.lines().last().unwrap_or_default();

                PreviewStatus::Invalid(reason.strip_prefix("error: ").unwrap_or(reason).to_owned())
            }
            Preview::Search(search) => search.preview_status(now),
        }
    }

    fn query(&self) -> SearchQuery {
        SearchQuery {
            text: self.query.lines().join(" "),
            kind: self.kind,
        }
    }

    /// Takes the preview's parts, as [`Preview::into_parts`] returns them, for a new preview, which the caller makes
    /// with the app and sets. The prompt is idle on the stack pane until then.
    fn take_preview(&mut self) -> (SearchScope, Option<Search>) {
        mem::replace(&mut self.preview, Preview::Idle(SearchScope::Stack)).into_parts()
    }
}

impl App {
    /// The open search prompt.
    pub(crate) fn search_prompt(&self) -> Option<&SearchPrompt> {
        match self.modes.input() {
            Some(OverlayState::Search(prompt)) => Some(prompt),
            Some(OverlayState::Editor(_) | OverlayState::Picker(_)) | None => None,
        }
    }

    /// Opens an empty search prompt, as a regex, which searches the open list (or the current search's scope while in
    /// the search list) or else what the focused pane shows, and whose up and down keys step through the history of the
    /// search.
    pub(super) fn open_search_prompt(&mut self) {
        let scope = match self.list().map(|list| list.kind()) {
            Some(ListKind::Search) => self
                .search
                .as_ref()
                .map_or_else(|| self.pane_scope(), |search| search.scope.clone()),
            Some(kind) => SearchScope::List(kind),
            None => self.pane_scope(),
        };

        self.search_history.shown = None;
        self.modes.open_input(OverlayState::Search(Box::new(SearchPrompt {
            query: TextArea::default(),
            kind: SearchKind::default(),
            preview: Preview::Idle(scope),
        })));
    }

    /// Edits the prompt's query with `key`. Up and down step through the history of the search, and right at the end of
    /// the query takes the rest of the newest query in the history that starts with it, which the prompt shows after
    /// the cursor.
    pub(super) fn input_in_prompt(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up => return self.step_through_history(true),
            KeyCode::Down => return self.step_through_history(false),
            _ => {}
        }

        let completion = self
            .search_completion()
            .filter(|_| key.code == KeyCode::Right)
            .map(str::to_owned);
        let Some(prompt) = self.search_prompt_mut() else {
            return;
        };
        let is_changed = match completion {
            Some(rest) => prompt.query.insert_str(rest),
            None => prompt.query.input(key),
        };
        if is_changed {
            self.preview_search();
        }
    }

    /// The rest of the newest query in the history of the search that starts with the prompt's query, of the same
    /// kind, while the cursor is at the end of the query.
    pub(crate) fn search_completion(&self) -> Option<&str> {
        let prompt = self.search_prompt()?;
        let [text] = prompt.query.lines() else {
            return None;
        };
        if prompt.query.cursor().1 != text.chars().count() {
            return None;
        }

        self.search_history.completion(text, prompt.kind)
    }

    /// Switches the prompt between a fuzzy query and a regex.
    pub(super) fn toggle_search_kind(&mut self) {
        let Some(prompt) = self.search_prompt_mut() else {
            return;
        };
        prompt.kind = match prompt.kind {
            SearchKind::Fuzzy => SearchKind::Regex,
            SearchKind::Regex => SearchKind::Fuzzy,
        };
        self.preview_search();
    }

    /// Searches the prompt's query as it is now. The search that the previous query started stops, and its matches
    /// stay until the new ones arrive, so that the highlights don't flash while the user types.
    pub(super) fn preview_search(&mut self) {
        let Some(prompt) = self.search_prompt_mut() else {
            return;
        };
        let query = prompt.query();
        let (scope, shown) = prompt.take_preview();
        let preview = match SearchPattern::new(&query) {
            Ok(Some(pattern)) => Preview::Search(Box::new(self.start_search(query, pattern, scope, shown))),
            Ok(None) => Preview::Idle(scope),
            Err(error) => Preview::Invalid { scope, error },
        };
        if let Some(prompt) = self.search_prompt_mut() {
            prompt.preview = preview;
        }
    }

    /// Searches the query of the prompt, and opens the list of its matches, which goes to the best-ranked match of a
    /// fuzzy query, or the first match at or after the focus of a regex, once the worker found them all. Until then the
    /// panes stay where they are. The list opens over the open list, as [`open_list`](Self::open_list) describes. A
    /// query without matches says so, and its list stays empty. An empty query closes the prompt as `esc` does, and a
    /// regex that doesn't compile keeps the prompt open.
    pub(super) fn run_search(&mut self) {
        let Some(prompt) = self.search_prompt_mut() else {
            return;
        };
        let query = prompt.query();
        let (scope, shown) = prompt.take_preview();
        let pattern = match SearchPattern::new(&query) {
            Ok(Some(pattern)) => pattern,
            Ok(None) => {
                self.modes.close();
                return;
            }
            Err(error) => {
                prompt.preview = Preview::Invalid { scope, error };
                return;
            }
        };

        // The search list replaces the prompt.
        self.modes.close();

        self.search_history.add(&query);
        let destination = match (query.kind, &scope) {
            (SearchKind::Fuzzy, _) => Destination::Best,
            (SearchKind::Regex, SearchScope::List(kind)) => Destination::FromItem(self.list_place(*kind).index),
            (SearchKind::Regex, _) => Destination::FromFocus(MatchPlace {
                path: Step::path(self.head_node()).collect(),
                start: 0,
            }),
        };

        let mut search = match shown {
            Some(preview) if preview.query == query => preview,
            _ => self.start_search(query, pattern, scope, None),
        };
        search.destination = Some(destination);
        let is_done = search.is_done;
        self.search = Some(search);
        self.set_list_place(ListKind::Search, ListPlace::default());
        self.open_list(ListKind::Search);

        if is_done {
            self.go_to_destination();
        }
    }

    /// Opens the search list of the last search at its place, and searches again if its document is gone.
    pub(super) fn open_search_list(&mut self) {
        self.open_list(ListKind::Search);
        self.search_again_without_its_document();
    }

    /// Searches again if the document of the last search is gone, as after the selection left the range that it looks
    /// through, once the search list brings the document back, so that its matches lead to the document's nodes.
    pub(super) fn search_again_without_its_document(&mut self) {
        let is_gone = self
            .search
            .as_ref()
            .is_some_and(|search| search.sources.document.is_some() && self.search_document().is_none());

        if is_gone && let Some(search) = &mut self.search {
            search.fingerprint = None;
            self.search_waits = true;
        }
    }

    /// The query of the last search, if there is one.
    pub(crate) fn search_query(&self) -> Option<&SearchQuery> {
        self.search.as_ref().map(|search| &search.query)
    }

    /// Resolves the range of the commits that the last search and the prompt look through in the new stack, which
    /// replaced `old`, as [`CommitRange::carry`] carries a range. A search keeps its version only while its range keeps
    /// its ends, and looks through the stack pane instead when the new stack has no commits.
    pub(super) fn carry_search_scope(&mut self, old: &StackModel) {
        let Some(new) = &self.stack else {
            return;
        };
        let scopes = [
            self.search.as_mut().map(|search| &mut search.scope),
            match self.modes.input_mut() {
                Some(OverlayState::Search(prompt)) => Some(prompt.preview.scope_mut()),
                Some(OverlayState::Editor(_) | OverlayState::Picker(_)) | None => None,
            },
        ];

        for scope in scopes.into_iter().flatten() {
            let (SearchScope::Files { range, version } | SearchScope::Diff { range, version, .. }) = scope else {
                continue;
            };
            match range.carry(old, new) {
                // A version belongs to one commit, so it stays only while the range keeps its ends.
                Some(carried) => {
                    if !carried.has_ends_of(range) {
                        *version = None;
                    }

                    *range = carried;
                }
                None => *scope = SearchScope::Stack,
            }
        }
    }

    /// Searches the last query and the prompt's query again where the texts that they look through changed, as after a
    /// reload, or once their document is ready, with its tree. The matches stay until the new ones arrive, and the list
    /// keeps its item by its key.
    ///
    /// A search of a list's rows waits while the list panel shows neither the list nor the matches, so that a reload
    /// doesn't format every row of a list that nothing shows. Its fingerprint is that of what the rows show rather than
    /// of their texts, which it formats only to search them.
    pub(super) fn search_again(&mut self) {
        self.search_waits = false;
        let current = |app: &Self, search: &Search| match search.scope {
            SearchScope::List(kind) => Some(app.rows_fingerprint(kind)),
            _ => app.search_sources(&search.scope).as_ref().map(Sources::fingerprint),
        };
        let shows = |app: &Self, search: &Search| match search.scope {
            SearchScope::List(kind) => [kind, ListKind::Search].contains(&app.list_panel_kind()),
            _ => true,
        };

        if let Some(mut search) = self.search.take() {
            let now = current(self, &search).filter(|_| shows(self, &search));
            self.search_waits |= now.is_none();
            self.search = Some(if now.is_some() && now != search.fingerprint {
                let (query, scope, destination) =
                    (search.query.clone(), search.scope.clone(), search.destination.take());
                let Ok(Some(pattern)) = SearchPattern::new(&query) else {
                    unreachable!("the last search's query compiled");
                };
                let mut again = self.start_search(query, pattern, scope, Some(search));
                again.destination = destination;

                again
            } else {
                search
            });
        }

        // The prompt is borrowed from the mode stack rather than through `search_prompt`, so that the flag can change.
        if let Some(OverlayState::Search(prompt)) = self.modes.input()
            && let Preview::Search(preview) = &prompt.preview
        {
            let now = current(self, preview);
            self.search_waits |= now.is_none();

            if now.is_some() && now != preview.fingerprint {
                self.preview_search();
            }
        }
    }

    /// Takes the matches that a worker found so far for the search request `id`, unless a newer search replaced it, and
    /// returns whether it took them. The worker found all of them if `done`.
    pub(super) fn searched(&mut self, id: u64, results: SearchResults, done: bool) -> bool {
        let comments = &self.comments;
        if let Some(OverlayState::Search(prompt)) = self.modes.input_mut()
            && let Preview::Search(preview) = &mut prompt.preview
            && preview.request == id
        {
            preview.take_results(results, done, comments);
            return true;
        }
        let Some(search) = self.search.as_mut().filter(|search| search.request == id) else {
            return false;
        };
        search.take_results(results, done, comments);

        if done {
            self.go_to_destination();
        }

        true
    }

    /// Whether a search that the prompt or the search list shows, which is still running, started to take long enough
    /// that it says that it is searching after `since`.
    pub(super) fn search_turned_slow(&self, since: Instant) -> bool {
        let preview = self.search_prompt().and_then(|prompt| match &prompt.preview {
            Preview::Search(search) => Some(&**search),
            Preview::Idle(_) | Preview::Invalid { .. } => None,
        });

        preview.into_iter().chain(&self.search).any(|search| {
            let slow_at = search.started + SEARCHING_DELAY;

            !search.is_done && since < slow_at && slow_at <= self.now.instant
        })
    }

    /// Whether the matches of the last search wait for the worker to find them all before the search list goes
    /// to the search's destination.
    pub(super) fn has_search_destination(&self) -> bool {
        self.search.as_ref().is_some_and(|search| search.destination.is_some())
    }

    /// The place of `found`, which outlasts a reload, if its document has its node.
    pub(super) fn match_place(&self, found: &SearchMatch) -> Option<MatchPlace> {
        Some(MatchPlace {
            path: Step::path_to(self.match_part(found)?).collect(),
            start: found.ranges.first().map_or(0, |range| range.start),
        })
    }

    /// The index of the first of `matches` at `place` or after it, in document order, if there is one. The node of
    /// `place` is the one that the search's document has at its path, or the nearest one.
    pub(super) fn match_at_or_after<'a>(
        &self,
        matches: impl IntoIterator<Item = &'a SearchMatch>,
        place: &MatchPlace,
    ) -> Option<usize> {
        let node = self.search_document()?.tree.find(&place.path);

        matches.into_iter().position(|found| {
            self.match_part(found).is_some_and(|other| {
                let other = other.node();
                // A match in the line of a token at `place` is at the place, as a match on the line itself is.
                match other.cmp_in_document(node.ancestor(other.level()).unwrap_or(node)) {
                    cmp::Ordering::Greater => true,
                    cmp::Ordering::Equal => found.ranges.first().is_some_and(|range| range.start >= place.start),
                    cmp::Ordering::Less => false,
                }
            })
        })
    }

    /// Whether the panes highlight the matches of a search whose worker hasn't sent any matches of the texts that it
    /// looks through now, so that the matches that it keeps are those of the texts before.
    pub(super) fn highlights_stale_matches(&self) -> bool {
        self.highlighted_search().is_some_and(|search| search.pending.is_some())
    }

    /// The bytes of the matches in the text of the node `node` of the document of `document`, whose text is `text`, if
    /// the matches were found in that text.
    pub(crate) fn matches_on(&self, document: &DocumentKey, node: NodeRef, text: MatchText<'_>) -> &[Range<u32>] {
        let Some((_, source, bytes)) = self.highlights_of(Some(document), &Highlighted::Node(node)) else {
            return &[];
        };
        let is_same_text = match (source, text) {
            (Source::Description { text: source, .. }, MatchText::Description(text)) => **source == *text,
            (Source::Diff { key, .. }, MatchText::File(text)) => key == text,
            (Source::Path { path, .. }, MatchText::Path(text)) => path == text,
            _ => false,
        };
        if is_same_text { bytes } else { &[] }
    }

    /// The bytes of the matches in the path of the folder of the directory `key` of the commit at `commit` of the
    /// document of `document`, followed by a `/`.
    pub(crate) fn folder_matches(&self, document: &DocumentKey, commit: u32, key: &RepoPath) -> &[Range<u32>] {
        self.highlights_of(Some(document), &Highlighted::Folder(commit, key.clone()))
            .map_or(&[], |(_, _, bytes)| bytes)
    }

    /// The searched text and byte ranges of the matches in the row of the item at `index` of the open list while the
    /// prompt searches the list.
    pub(crate) fn row_matches(&self, index: usize) -> Option<(&str, &[Range<u32>])> {
        let index = u32::try_from(index).ok()?;
        match self.highlights_of(None, &Highlighted::Item(index)) {
            Some((_, Source::Item { text, .. }, bytes)) if !bytes.is_empty() => Some((text, bytes)),
            _ => None,
        }
    }

    /// The progress of the last search, if any.
    pub fn search_progress(&self) -> Option<SearchProgress<'_>> {
        self.search.as_ref().map(|search| search.progress(self.now.instant))
    }

    /// The document of the last search, if the app has it.
    pub(super) fn search_document(&self) -> Option<&Document> {
        self.document_with_key(self.search.as_ref()?.sources.document.as_ref()?)
    }

    /// Whether the matches of the last search lead to the nodes of the stack's document.
    pub(super) fn searches_stack(&self) -> bool {
        self.search
            .as_ref()
            .is_some_and(|search| search.sources.document == Some(DocumentKey::Stack))
    }

    /// The scope of the last search, if there is one.
    pub(super) fn search_scope(&self) -> Option<&SearchScope> {
        self.search.as_ref().map(|search| &search.scope)
    }

    /// The starting stack commit index and combined document of the last search, when it searched a combined document
    /// that is still loaded.
    pub(super) fn search_combined_document(&self) -> Option<(usize, &Document)> {
        let Some(DocumentKey::Combined(range)) = self.search.as_ref()?.sources.document else {
            return None;
        };

        Some((range.first, self.document_with_key(&DocumentKey::Combined(range))?))
    }

    /// Whether the last search targets a multi-commit files or diff scope (not a historical version).
    pub(super) fn searches_combined(&self) -> bool {
        matches!(
            self.search_scope(),
            Some(SearchScope::Files { range, version: None } | SearchScope::Diff { range, version: None, .. })
                if !range.is_one()
        )
    }

    /// Whether a combined files/diff search is still waiting for its document or re-search results after a reload.
    pub(super) fn is_combined_search_loading(&self) -> bool {
        self.searches_combined()
            && (self.search_waits
                || self
                    .search
                    .as_ref()
                    .is_some_and(|search| search.pending.is_some() || !search.is_done))
    }

    /// Whether any comment match in `range` of the current comments-list search is markable, in O(1).
    pub(super) fn has_markable_in_search(&self, range: Range<usize>) -> bool {
        let Some(search) = &self.search else {
            return false;
        };

        range.start < range.end
            && search.markable_prefix.get(range.end).copied().unwrap_or(0)
                > search.markable_prefix.get(range.start).copied().unwrap_or(0)
    }

    /// Whether the last search looks through the comments list.
    pub(super) fn searches_comments(&self) -> bool {
        self.search
            .as_ref()
            .is_some_and(|search| search.scope == SearchScope::List(ListKind::Comments))
    }

    /// The source of `found`, a match of the last search.
    pub(crate) fn match_source(&self, found: &SearchMatch) -> Option<&Source> {
        self.search.as_ref()?.sources.texts.get(found.source as usize)
    }

    /// The node or the folder that `found`, a match of the last search, leads to, in the search's document, if it has
    /// it: the commit of a description in the stack pane's search, and else the line, the file or the folder of the
    /// match, or the part of a list's item.
    pub(crate) fn match_part(&self, found: &SearchMatch) -> Option<Part<'_, HunkId>> {
        let search = self.search.as_ref()?;
        let source = search.sources.texts.get(found.source as usize)?;
        if let Source::Item { item, .. } = source {
            return self.item_part(item);
        }

        let tree = &self.search_document()?.tree;
        let node = |node: NodeRef| {
            let commit = tree.root().child(node.commit as usize)?;
            let Some(entry) = node.entry else {
                return Some(commit);
            };
            let entry = commit.child(entry as usize)?;

            match (node.hunk, node.line) {
                (Some(hunk), Some(line)) => entry.child(hunk as usize)?.child(line as usize),
                (Some(hunk), None) => entry.child(hunk as usize),
                (None, _) => Some(entry),
            }
        };

        match source {
            Source::Description { entry, .. } if search.scope == SearchScope::Stack => {
                node(NodeRef { entry: None, ..*entry }).map(Part::Node)
            }
            Source::Description { entry, .. } => {
                node(NodeRef::line(entry.commit, entry.entry?, 0, found.line)).map(Part::Node)
            }
            Source::Path { entry, .. } => node(*entry).map(Part::Node),
            Source::Diff { entry, .. } => {
                node(NodeRef::line(entry.commit, entry.entry?, found.hunk, found.line)).map(Part::Node)
            }
            Source::Folder { commit, key } => tree
                .root()
                .child(*commit as usize)?
                .folders()
                .find(|folder| folder.key() == key)
                .map(Part::Folder),
            Source::Item { .. } => unreachable!("handled above"),
        }
    }

    /// The selection of `part`, the part of a match of the last search in the search's document: its commit for a
    /// search of the stack pane, or the range of a search of the files or the diff pane with the part inside it.
    pub(super) fn matches_selection(&self, part: Part<'_, HunkId>) -> Option<Selection> {
        let scope = &self.search.as_ref()?.scope;
        let Some(range) = scope.range_selection() else {
            return Some(self.stack_part_selection(part));
        };
        let commits = range.commits()?;

        Some(Selection::of_part(commits, part).with_entry(range.entry().cloned()))
    }

    /// The selection of the range and the entries that the last search looks through. The search list selects it while
    /// the search's document is gone.
    pub(super) fn search_scope_selection(&self) -> Option<Selection> {
        let scope = &self.search.as_ref()?.scope;
        let inside = match scope {
            SearchScope::Diff {
                entries: Some(entries), ..
            } => Some(Inside {
                files: Nodes::Awaiting(Keys::Document(entries.clone())),
                diff: None,
            }),
            _ => None,
        };

        Some(scope.range_selection()?.with_inside(inside, Depth::Files))
    }

    /// The item of a list that `item`, an item of the search list, found in a search of the list, or `item` itself.
    pub(super) fn searched_item<'a>(&'a self, item: &'a ListItem) -> &'a ListItem {
        match item {
            ListItem::Match(found) => match self.match_source(found) {
                Some(Source::Item { item, .. }) => item,
                _ => item,
            },
            ListItem::Comment(_) | ListItem::Unreviewed { .. } => item,
        }
    }

    /// The key that finds the item of `found` among the matches of a later search of the same scope.
    pub(super) fn match_key(&self, found: &SearchMatch) -> Option<ItemKey> {
        match self.match_source(found)? {
            Source::Item { item, .. } => self.item_key(item),
            _ => self.match_place(found).map(ItemKey::Match),
        }
    }

    /// The matches of the last search, in the order of the rows.
    pub fn search_matches(&self) -> &[SearchMatch] {
        self.search.as_ref().map_or(&[], |search| &search.results.matches)
    }

    /// The revision of the matches of the search, while there is one.
    pub(super) fn search_revision(&self) -> Option<Revision> {
        self.search.as_ref().map(|search| search.revision)
    }

    /// What the focused pane shows: the pane at the selection's depth.
    fn pane_scope(&self) -> SearchScope {
        let (Some(commits), version, inside) = (
            self.selection.commits(),
            self.selection.entry(),
            self.selection.inside(),
        ) else {
            return SearchScope::Stack;
        };
        match self.selection.depth() {
            Depth::Stack => SearchScope::Stack,
            Depth::Files => SearchScope::Files {
                range: commits.clone(),
                version: version.cloned(),
            },
            Depth::Diff => {
                let entries = inside.and_then(|inside| match &inside.files {
                    Nodes::Found(entries) => Some(entries.keys(self.tree_holding(entries)?)),
                    Nodes::Awaiting(Keys::Document(keys)) => Some(keys.clone()),
                    Nodes::Awaiting(Keys::FirstEntry) => None,
                });

                SearchScope::Diff {
                    range: commits.clone(),
                    version: version.cloned(),
                    entries,
                }
            }
        }
    }

    /// Shows the query before the prompt's in the history of the search, or the one after it, in the prompt, with how
    /// it matches.
    fn step_through_history(&mut self, older: bool) {
        let Some(OverlayState::Search(prompt)) = self.modes.input_mut() else {
            return;
        };

        let history = &mut self.search_history;
        let count = history.queries.len();
        history.shown = match (history.shown, older) {
            (None, true) => count.checked_sub(1),
            (Some(shown), true) => Some(shown.saturating_sub(1)),
            (Some(shown), false) => Some(shown + 1).filter(|&next| next < count),
            (None, false) => None,
        };
        let shown = history.shown.map(|shown| &history.queries[shown]);
        let mut query = TextArea::new(vec![shown.map_or_else(String::new, |shown| shown.text.clone())]);
        query.move_cursor(ratatui_textarea::CursorMove::End);
        prompt.query = query;

        if let Some(shown) = shown {
            prompt.kind = shown.kind;
        }

        self.preview_search();
    }

    /// Asks a worker for the matches of `pattern` in `scope`, and returns the search, which keeps the matches of
    /// `shown` until the worker finds its own. A scope whose document isn't ready waits for it.
    fn start_search(
        &mut self,
        query: SearchQuery,
        pattern: SearchPattern,
        scope: SearchScope,
        shown: Option<Search>,
    ) -> Search {
        let cancel = Arc::new(AtomicBool::new(false));
        let request = self.requests.next();
        let pending = self.search_sources(&scope);

        if let (SearchScope::List(kind), Some(pending)) = (&scope, &pending) {
            self.list_sources = Some((self.rows_fingerprint(*kind), pending.texts.clone()));
        }

        self.search_waits |= pending.is_none();

        if let Some(pending) = &pending {
            self.effects.push(Effect::Search(Box::new(SearchRequest {
                id: request,
                pattern,
                paths: matches!(scope, SearchScope::Files { .. }),
                // A search of the stack pane leads to commits, so the lines of a description are one item.
                one_item_per_source: scope == SearchScope::Stack,
                sources: pending.texts.clone(),
                cancel: cancel.clone(),
            })));
            self.effects.push(Effect::WakeAfter(SEARCHING_DELAY));
        }

        let fingerprint = pending.as_ref().map(|pending| match scope {
            SearchScope::List(kind) => self.rows_fingerprint(kind),
            _ => pending.fingerprint(),
        });
        // The matches of `shown` stay, with the sources that they are in.
        let (results, sources, markable_prefix) = match shown {
            Some(mut shown) => (
                mem::take(&mut shown.results),
                shown.sources.clone(),
                mem::take(&mut shown.markable_prefix),
            ),
            None => (
                SearchResults::default(),
                Sources {
                    document: None,
                    texts: Arc::from([]),
                },
                Vec::new(),
            ),
        };

        Search {
            query,
            scope,
            sources,
            pending,
            fingerprint,
            request,
            cancel,
            is_done: false,
            results,
            markable_prefix,
            revision: Revision::next(),
            destination: None,
            started: self.now.instant,
        }
    }

    /// The texts that a search in `scope` looks through now, in the order of the rows, and the document whose nodes
    /// they lead to, or `None` while the scope's document isn't ready.
    fn search_sources(&self, scope: &SearchScope) -> Option<Sources> {
        let (document, bound, key) = match scope {
            SearchScope::Stack => {
                let sources = (0..)
                    .zip(self.commits())
                    .filter_map(|(commit, model)| {
                        Some(Source::Description {
                            entry: NodeRef::entry(commit, 0),
                            text: model.description()?.text.clone(),
                        })
                    })
                    .collect();
                return Some(Sources {
                    document: Some(DocumentKey::Stack),
                    texts: sources,
                });
            }
            SearchScope::List(kind) => {
                if let Some((fingerprint, texts)) = &self.list_sources
                    && *fingerprint == self.rows_fingerprint(*kind)
                {
                    return Some(Sources {
                        document: None,
                        texts: texts.clone(),
                    });
                }

                let mut buf = String::new();
                let sources = match self.list_items(*kind) {
                    // The rows of the unreviewed list are made from the stack's tree, so the search waits until the
                    // tree has the commits.
                    ListItems::Unreviewed(_) if self.stack_document.tree_is_stale => return None,
                    ListItems::Unreviewed(unreviewed) => unreviewed
                        .iter()
                        .map(|(commit, target)| {
                            let item = ListItem::Unreviewed {
                                commit,
                                target: target.clone(),
                            };
                            ListSearchFields::write_unreviewed_text(self, commit, target, &mut buf);

                            Source::Item {
                                text: buf.as_str().into(),
                                item,
                            }
                        })
                        .collect(),
                    items => (0..items.len())
                        .filter_map(|index| {
                            let item = items.get(index)?;
                            ListSearchFields::write_item_text(self, &item, &mut buf);

                            Some(Source::Item {
                                text: buf.as_str().into(),
                                item,
                            })
                        })
                        .collect(),
                };
                return Some(Sources {
                    document: None,
                    texts: sources,
                });
            }
            SearchScope::Files { .. } | SearchScope::Diff { .. } => {
                let selection = scope.range_selection()?;
                let (document, bound) = self.range_document(&selection)?;
                let key = self.scope(&selection).map(|scope| scope.key().clone());

                (document, bound, key)
            }
        };
        let commit = bound.index_in_parent() as u32;
        let model = document.commits.get(commit as usize)?;
        let mut sources = Vec::new();

        match scope {
            SearchScope::Files { .. } => {
                // Every row, also those inside closed folders, which open when a match leads into them.
                let mut folds = Folds::default();
                folds.set_layout(self.view_options.folds.layout());

                for row in folds.rows(bound) {
                    match row {
                        Part::Folder(folder) => {
                            sources.push(Source::Folder {
                                commit,
                                key: folder.key().clone(),
                            });
                        }
                        Part::Node(entry) => {
                            let index = entry.index_in_parent();

                            if let Some(Entry::File(file)) = model.entry(index) {
                                sources.push(Source::Path {
                                    entry: NodeRef::entry(commit, index as u32),
                                    path: file.path.clone(),
                                });
                            }
                        }
                    }
                }
            }
            SearchScope::Diff { entries, .. } => {
                let restored = entries
                    .as_ref()
                    .map(|keys| jujuba_outline::Selection::restore(&document.tree, keys).0);
                let entries = match &restored {
                    Some(entries) => Either::Left(
                        entries
                            .runs_at(&document.tree, Level::Entry)
                            .filter(|[first, _]| first.parent().is_some_and(|parent| parent.id() == bound.id()))
                            .flat_map(|[first, last]| first.index_in_parent()..=last.index_in_parent()),
                    ),
                    None => Either::Right(0..bound.children().len()),
                };
                for entry in entries {
                    let node = NodeRef::entry(commit, entry as u32);

                    match model.entry(entry) {
                        Some(Entry::Description(description)) => {
                            // An interdiff shows the change of a description as the rows of a diff, which the search
                            // doesn't look through.
                            if matches!(description.lines, DescriptionLines::Text { .. }) {
                                sources.push(Source::Description {
                                    entry: node,
                                    text: description.text.clone(),
                                });
                            }
                        }
                        Some(Entry::File(file)) => sources.push(Source::Diff {
                            entry: node,
                            key: file.key.clone(),
                            path: file.path.clone(),
                        }),
                        None => {}
                    }
                }
            }
            SearchScope::Stack | SearchScope::List(_) => unreachable!("handled above"),
        }

        Some(Sources {
            document: key,
            texts: sources.into(),
        })
    }

    /// The document that `selection`, the selection of a range that a search looks through, names, and the commit
    /// node that stands for the range there, once it listed its files and its tree has them.
    fn range_document(&self, selection: &Selection) -> Option<(&Document, Node<'_, HunkId>)> {
        let scope = self
            .scope(selection)
            .filter(|scope| !scope.is_listing() && !scope.document.tree_is_stale)?;

        Some((scope.document, scope.bound))
    }

    /// The document whose nodes `key` names, if the app has it.
    fn document_with_key(&self, key: &DocumentKey) -> Option<&Document> {
        match key {
            DocumentKey::Stack => Some(&self.stack_document),
            DocumentKey::Entry { .. } | DocumentKey::Combined(_) => Some(&self.documents.get(key)?.document),
        }
    }

    /// Moves the search list of a new query to the query's destination, once the worker found all the matches,
    /// or says that the query found none. A search list that the user closed meanwhile opens there next time.
    fn go_to_destination(&mut self) {
        let Some(destination) = self.search.as_mut().and_then(|search| search.destination.take()) else {
            return;
        };

        let matches = self.search_matches();
        let index = match destination {
            Destination::Best => matches
                .iter()
                .enumerate()
                .max_by_key(|(index, found)| (found.score, cmp::Reverse(*index)))
                .map(|(index, _)| index),
            Destination::FromFocus(place) => self.match_at_or_after(matches, &place).or(Some(0)),
            Destination::FromItem(item) => Some(
                matches
                    .iter()
                    .position(|found| found.source as usize >= item)
                    .unwrap_or(0),
            ),
        };
        let Some(found) = index.and_then(|index| matches.get(index)) else {
            if let Some(search) = &self.search {
                self.notify(Warning::NoMatches(search.query.text.clone()));
            }
            return;
        };
        let place = ListPlace {
            item: self.item_key(&ListItem::Match(found.clone())),
            index: index.unwrap_or_default(),
        };
        self.go_to_search_place(place);
    }

    /// The open search prompt, to change it.
    fn search_prompt_mut(&mut self) -> Option<&mut SearchPrompt> {
        match self.modes.input_mut() {
            Some(OverlayState::Search(prompt)) => Some(prompt),
            Some(OverlayState::Editor(_) | OverlayState::Picker(_)) | None => None,
        }
    }

    /// The search whose matches the panes highlight: the prompt's while the prompt is open, or else the last search
    /// while the list of its matches is the open list.
    fn highlighted_search(&self) -> Option<&Search> {
        match self.search_prompt() {
            Some(prompt) => match &prompt.preview {
                Preview::Search(preview) => Some(preview),
                Preview::Idle(_) | Preview::Invalid { .. } => None,
            },
            None if self.list().is_some_and(|list| list.kind() == ListKind::Search) => self.search.as_ref(),
            None => None,
        }
    }

    /// The highlighted search's matches of `highlighted`, a row of the document of `document`, or of a list if
    /// `document` is `None`.
    fn highlights_of(
        &self,
        document: Option<&DocumentKey>,
        highlighted: &Highlighted,
    ) -> Option<(&Search, &Source, &[Range<u32>])> {
        let search = self.highlighted_search()?;
        if document != search.sources.document.as_ref() {
            return None;
        }

        let found = search.results.highlights.get(highlighted)?;

        Some((search, search.sources.texts.get(found.source as usize)?, &found.ranges))
    }
}

/// The most matches that a search finds, so that a query such as `e` can't fill the memory.
pub(crate) const MAX_MATCHES: usize = 10_000;

/// The texts that a search looks through, in the order of the rows, and the document whose nodes their matches lead
/// to, or `None` for the rows of a list.
#[derive(Clone)]
struct Sources {
    document: Option<DocumentKey>,
    texts: Arc<[Source]>,
}

impl Sources {
    /// The fingerprint of the texts: their contents, and the nodes that they lead to.
    fn fingerprint(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.texts.hash(&mut hasher);

        hasher.finish()
    }
}

/// What a row that the view draws shows, by which it finds its matches.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Highlighted {
    Node(NodeRef),
    Folder(u32, RepoPath),
    Item(u32),
}

/// Where the search list goes once the worker finds them.
enum Destination {
    /// The best-ranked match, the first of those that rank the same, for a new fuzzy query.
    Best,

    /// The first match at or after the place of the focus, or else the first match, for a new regex.
    FromFocus(MatchPlace),

    /// The first match at or after the item at this index of the list, for a new regex in a list.
    FromItem(usize),
}

/// The search of the prompt's query as the user typed it, whose matches the prompt counts and the panes highlight. It
/// holds what the search looks through, which a new stack carries as it carries the last search's.
enum Preview {
    /// A query that has nothing to match, such as an empty one.
    Idle(SearchScope),

    /// A regex that doesn't compile.
    Invalid {
        scope: SearchScope,
        error: regex::Error,
    },

    Search(Box<Search>),
}

impl Preview {
    /// What the search looks through, and the search, if there is one, whose matches show until the next search's
    /// arrive.
    fn into_parts(self) -> (SearchScope, Option<Search>) {
        match self {
            Self::Idle(scope) | Self::Invalid { scope, .. } => (scope, None),
            Self::Search(search) => (search.scope.clone(), Some(*search)),
        }
    }

    fn scope_mut(&mut self) -> &mut SearchScope {
        match self {
            Self::Idle(scope) | Self::Invalid { scope, .. } => scope,
            Self::Search(search) => &mut search.scope,
        }
    }
}

/// Whether `pattern`, a regex, matches an upper-case letter literally, rather than in an escape such as `\W` or a
/// class such as `\p{Greek}`. A regex that doesn't parse has none.
fn has_upper_case_literal(pattern: &str) -> bool {
    /// Finds an upper-case letter in the literals and the classes' literals of a regex.
    struct UpperCase;

    impl ast::Visitor for UpperCase {
        type Output = ();
        type Err = ();

        fn finish(self) -> Result<(), ()> {
            Ok(())
        }

        fn visit_pre(&mut self, ast: &Ast) -> Result<(), ()> {
            match ast {
                Ast::Literal(literal) if literal.c.is_uppercase() => Err(()),
                _ => Ok(()),
            }
        }

        fn visit_class_set_item_pre(&mut self, item: &ast::ClassSetItem) -> Result<(), ()> {
            match item {
                ast::ClassSetItem::Literal(literal) if literal.c.is_uppercase() => Err(()),
                ast::ClassSetItem::Range(range) if range.start.c.is_uppercase() || range.end.c.is_uppercase() => {
                    Err(())
                }
                _ => Ok(()),
            }
        }
    }

    ast::parse::Parser::new()
        .parse(pattern)
        .is_ok_and(|ast| ast::visit(&ast, UpperCase).is_err())
}

/// The most queries that the history of the search keeps.
const MAX_HISTORY: usize = 100;

/// How long a search runs before the prompt and the header of the search list say that it is still searching. Most
/// searches end sooner, and the previous matches stay meanwhile rather than flash.
const SEARCHING_DELAY: Duration = Duration::from_millis(200);
