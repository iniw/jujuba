//! The pickers: of the base and the head of the range under review, of the branch and of the workspace to review.
//!
//! A picker is a text input over a list of entries, which the typed text filters fuzzily without changing their order,
//! with the best match selected. The pickers list their entries in the order of `jj log`, as the stack pane does.
//! A picker opens with an empty query, and while the query is empty, what is under review now is selected, so that
//! `enter` keeps it: the entry of the workspace or the branch in its place in the list, or the end's revset, which no
//! entry is, as a first row of its own. `enter` always picks the selected row.
//!
//! The picker of an end of the range lists recent commits and bookmarks, and also takes a revset, which a worker
//! resolves at the stack's operation as the user types. Once the typed text resolves, the first row is the revset as
//! typed, selected, followed by the commits that it names, so that a revset such as `trunk()` stays a revset rather
//! than the ID of the commit that it names now. `enter` before the worker resolved the typed text waits for it, and
//! then picks the selected row of what it found.

use std::{borrow::Cow, path::PathBuf, time::Duration};

use itertools::Itertools as _;
use nucleo_matcher::{Config, Matcher, Utf32Str};
use ratatui_textarea::TextArea;
use repo::{Branch, CommitMetadata, RangeEnd, ResolveError, Revset, Stack, WorkspaceSummary, WorkspacesError};

use crate::app::{App, Effect, ErrorChain, HighlightedRevset, OverlayState, fuzzy_pattern, notice::Warning};

/// An open picker.
pub(crate) enum PickerState {
    Workspace(Picker<WorkspaceSummary>),
    Branch(Picker<Branch>),
    Range(RangePicker),
}

impl PickerState {
    /// What the picker picks.
    pub(crate) fn kind(&self) -> keymap::Picker {
        match self {
            Self::Workspace(_) => keymap::Picker::Workspace,
            Self::Branch(_) => keymap::Picker::Branch,
            Self::Range(RangePicker {
                end: RangeEnd::Base, ..
            }) => keymap::Picker::Base,
            Self::Range(RangePicker {
                end: RangeEnd::Head, ..
            }) => keymap::Picker::Head,
        }
    }

    pub(crate) fn query(&self) -> &TextArea<'static> {
        match self {
            Self::Workspace(picker) => &picker.query,
            Self::Branch(picker) => &picker.query,
            Self::Range(range) => &range.picker.query,
        }
    }

    /// The rows that the picker shows, and the index of the selected one.
    pub(crate) fn rows(&self) -> (Vec<PickerRow<'_>>, usize) {
        match self {
            Self::Workspace(picker) => (picker.rows(PickerRow::Workspace).collect(), picker.selected),
            Self::Branch(picker) => (picker.rows(PickerRow::Branch).collect(), picker.selected),
            Self::Range(range) => match &range.typed {
                TypedRevset::Resolved { commits, selected } => {
                    let revset = PickerRow::Revset {
                        revset: range.picker.text(),
                        spans: &range.query_spans,
                        commit_count: commits.len(),
                    };
                    let rows = [revset]
                        .into_iter()
                        .chain(commits.iter().map(|commit| PickerRow::Commit(&commit.commit)))
                        .collect();
                    (rows, *selected)
                }
                TypedRevset::Empty | TypedRevset::Resolving { .. } | TypedRevset::Invalid(_) => (
                    range.picker.rows(|commit| PickerRow::Commit(&commit.commit)).collect(),
                    range.picker.selected,
                ),
            },
        }
    }

    fn query_mut(&mut self) -> &mut TextArea<'static> {
        match self {
            Self::Workspace(picker) => &mut picker.query,
            Self::Branch(picker) => &mut picker.query,
            Self::Range(range) => &mut range.picker.query,
        }
    }

    /// The index of the selected row, and the number of rows.
    fn selected_mut(&mut self) -> (&mut usize, usize) {
        match self {
            Self::Workspace(picker) => (&mut picker.selected, picker.rows.len()),
            Self::Branch(picker) => (&mut picker.selected, picker.rows.len()),
            Self::Range(range) => match &mut range.typed {
                TypedRevset::Resolved { commits, selected } => (selected, commits.len() + 1),
                TypedRevset::Empty | TypedRevset::Resolving { .. } | TypedRevset::Invalid(_) => {
                    (&mut range.picker.selected, range.picker.rows.len())
                }
            },
        }
    }
}

/// A text input over entries, which a worker lists, and which the typed text filters.
pub(crate) struct Picker<T> {
    pub(crate) query: TextArea<'static>,

    /// The name of what is under review now, such as the workspace's name or the end's revset, which the picker selects
    /// while the query is empty.
    current: Option<String>,

    /// The entries, once a worker listed them, or the error of the listing.
    listing: Option<Result<Vec<T>, String>>,

    /// The rows that the picker shows.
    rows: Vec<Row>,

    selected: usize,
}

impl<T: Filtered> Picker<T> {
    /// The typed text, in one line.
    pub(crate) fn text(&self) -> String {
        self.query.lines().join(" ")
    }

    /// The number of entries that the typed text matches.
    pub(crate) fn count(&self) -> usize {
        if self.text().trim().is_empty() {
            self.entries().len()
        } else {
            self.rows.len()
        }
    }

    /// The name of what is under review now.
    pub(crate) fn current(&self) -> Option<&str> {
        self.current.as_deref()
    }

    /// The error of the listing.
    pub(crate) fn error(&self) -> Option<&str> {
        self.listing.as_ref()?.as_ref().err().map(String::as_str)
    }

    /// Whether the worker is still listing the entries.
    pub(crate) fn is_listing(&self) -> bool {
        self.listing.is_none()
    }

    /// A picker with an empty query, which selects `current`.
    fn new(current: Option<String>) -> Self {
        let mut picker = Self {
            query: TextArea::default(),
            current,
            listing: None,
            rows: Vec::new(),
            selected: 0,
        };
        picker.filter();

        picker
    }

    /// Takes the entries that a worker listed, or the error of the listing.
    fn listed(&mut self, listing: Result<Vec<T>, String>) {
        self.listing = Some(listing);
        self.filter();
    }

    /// The listed entries, none before the worker listed them.
    fn entries(&self) -> &[T] {
        match &self.listing {
            Some(Ok(entries)) => entries,
            _ => &[],
        }
    }

    /// Lists the entries that the typed text matches, and selects the best match. An empty query lists every entry and
    /// selects the one that is under review, or lists what is under review first, selected, when no entry is it.
    fn filter(&mut self) {
        let text = self.text();
        let entries = self.entries();
        (self.rows, self.selected) = if text.trim().is_empty() {
            let current = self.current.as_deref();
            let current_entry = current.and_then(|current| entries.iter().position(|entry| entry.is(current)));
            let current_row = current.filter(|_| current_entry.is_none()).map(|_| Row::Current);
            let rows = current_row.into_iter().chain((0..entries.len()).map(Row::Entry));

            (rows.collect(), current_entry.unwrap_or(0))
        } else {
            let (indices, best) = fuzzy_filter(&text, entries.iter().map(Filtered::text));
            (indices.into_iter().map(Row::Entry).collect(), best)
        };
    }

    /// The rows that the picker shows, with `entry` making the row of an entry.
    fn rows<'a>(&'a self, entry: impl Fn(&'a T) -> PickerRow<'a>) -> impl Iterator<Item = PickerRow<'a>> {
        self.rows.iter().map(move |row| match row {
            Row::Current => PickerRow::Current(self.current.as_deref().expect("a current row has a current value")),
            Row::Entry(index) => entry(&self.entries()[*index]),
        })
    }
}

/// An open picker of the base or the head of the range.
pub(crate) struct RangePicker {
    pub(crate) end: RangeEnd,

    /// The recent commits and bookmarks, which the typed text filters while it doesn't resolve.
    pub(crate) picker: Picker<PickerCommit>,

    pub(crate) typed: TypedRevset,

    /// The spans of the typed text with its syntax highlighted as a revset, which the query and the row of the typed
    /// revset show.
    pub(crate) query_spans: HighlightedRevset,

    /// The spans of the end's revset with its syntax highlighted, which the first row shows while the query is empty.
    pub(crate) current_spans: HighlightedRevset,
}

/// What the typed text of a picker of the range names as a revset.
pub(crate) enum TypedRevset {
    Empty,

    /// A worker resolves the typed text for the request `request`. `picks` says that the user pressed `enter`, which
    /// picks once the worker found the rows.
    Resolving {
        request: u64,
        picks: bool,
    },

    /// The commits that the typed revset names, and the selected row: 0 for the revset itself, then the commits.
    Resolved {
        commits: Vec<PickerCommit>,
        selected: usize,
    },

    /// The error of the typed text as a revset.
    Invalid(String),
}

/// A commit that a picker of the range lists.
#[derive(Clone, Debug)]
pub(crate) struct PickerCommit {
    pub(crate) commit: CommitMetadata,

    /// The change ID, the bookmarks and the title, which the typed text filters.
    label: String,
}

impl PickerCommit {
    fn new(commit: CommitMetadata) -> Self {
        let change: &str = commit.change_id.as_ref();
        let bookmarks = commit
            .bookmarks
            .iter()
            .format_with("", |bookmark, f| f(&format_args!(" {bookmark}")));
        let title = commit.description.lines().next().unwrap_or_default();
        let label = format!("{}{bookmarks} {title}", &change[..change.len().min(8)]);

        Self { commit, label }
    }
}

/// A row of an open picker.
#[derive(Debug)]
pub(crate) enum PickerRow<'a> {
    /// What is under review now, by its name, which picking keeps.
    Current(&'a str),

    /// The typed revset as it is, and the number of commits that it names.
    Revset {
        revset: String,
        spans: &'a HighlightedRevset,
        commit_count: usize,
    },

    Commit(&'a CommitMetadata),
    Workspace(&'a WorkspaceSummary),
    Branch(&'a Branch),
}

/// A request to resolve `revset` at the operation of `stack`, for the picker of the range.
#[derive(Debug)]
pub(crate) struct ResolveRequest {
    pub(crate) id: u64,
    pub(crate) stack: Stack,
    pub(crate) revset: Revset,
    pub(crate) purpose: Resolving,
}

/// What a picker resolves a revset for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolving {
    /// The commits that the picker lists before the user types.
    Listing,

    /// The commits that the typed revset names.
    Query,
}

/// An entry of a picker.
pub(crate) trait Filtered {
    /// The text by which the typed text of a picker filters the entry.
    fn text(&self) -> Cow<'_, str>;

    /// Whether the entry is what is under review now, `current`, which the picker selects while the query is empty.
    fn is(&self, current: &str) -> bool;
}

impl Filtered for WorkspaceSummary {
    fn text(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.name)
    }

    fn is(&self, current: &str) -> bool {
        self.name == current
    }
}

impl Filtered for Branch {
    fn text(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.name)
    }

    fn is(&self, current: &str) -> bool {
        self.name == current
    }
}

impl Filtered for PickerCommit {
    fn text(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.label)
    }

    /// A commit is never the end's revset, though a bookmark of the commit can be: picking the commit would pin the end
    /// to it rather than follow the revset, so the revset keeps its own row.
    fn is(&self, _: &str) -> bool {
        false
    }
}

impl App {
    /// Opens the picker of `end` of the range, whose first row is the end's revset.
    pub(super) fn open_range_picker(&mut self, end: RangeEnd) {
        if self.stack.is_none() {
            return self.notify(Warning::StackLoading);
        }

        let current = self.reviewing.end(end).to_string();
        let current_spans = HighlightedRevset::parse(&current, self.now.instant + REVSET_DEADLINE);
        self.modes
            .open_input(OverlayState::Picker(Box::new(PickerState::Range(RangePicker {
                end,
                picker: Picker::new(Some(current)),
                typed: TypedRevset::Empty,
                query_spans: HighlightedRevset::default(),
                current_spans,
            }))));
        self.resolve(LISTING.to_owned(), Resolving::Listing);
    }

    /// Opens the picker of the workspace, and asks a worker for the workspaces of the repository.
    pub(super) fn open_workspace_picker(&mut self) {
        let Some(stack) = &self.stack else {
            return self.notify(Warning::StackLoading);
        };

        self.effects.push(Effect::ListWorkspaces(Box::new(stack.stack.clone())));
        let current = self.workspace_name().map(str::to_owned);
        self.modes
            .open_input(OverlayState::Picker(Box::new(PickerState::Workspace(Picker::new(
                current,
            )))));
    }

    /// Opens the picker of the branch, and asks a worker for the branches of the local bookmarks.
    pub(super) fn open_branch_picker(&mut self) {
        let Some(stack) = &self.stack else {
            return self.notify(Warning::StackLoading);
        };

        self.effects.push(Effect::ListBranches(Box::new(stack.stack.clone())));
        let current = self.reviewing.branch_name().map(str::to_owned);
        self.modes
            .open_input(OverlayState::Picker(Box::new(PickerState::Branch(Picker::new(
                current,
            )))));
    }

    /// Inserts `text` in the open picker's query.
    pub(super) fn paste_in_picker(&mut self, text: &str) {
        if let Some(picker) = self.picker_mut() {
            picker.query_mut().insert_str(text.replace(['\r', '\n'], " "));
            self.picker_query_changed();
        }
    }

    /// Passes `key` to the open picker's query.
    pub(super) fn input_in_picker(&mut self, key: crossterm::event::KeyEvent) {
        if self.picker_mut().is_some_and(|picker| picker.query_mut().input(key)) {
            self.picker_query_changed();
        }
    }

    /// Takes the commits that a worker resolved for the request `id`, unless the picker closed or the query changed,
    /// and picks the selected row if the user pressed `enter` meanwhile. Returns whether it took them.
    pub(super) fn resolved(
        &mut self,
        id: u64,
        purpose: Resolving,
        result: Result<Vec<CommitMetadata>, ResolveError>,
    ) -> bool {
        let Some(PickerState::Range(range)) = self.picker_mut() else {
            return false;
        };
        let commits = |commits: Vec<CommitMetadata>| commits.into_iter().map(PickerCommit::new).collect();

        match (purpose, result) {
            (Resolving::Listing, result) => {
                range
                    .picker
                    .listed(result.map(commits).map_err(|error| ErrorChain(&error).to_string()));
            }
            (Resolving::Query, result) => {
                let TypedRevset::Resolving { request, picks } = range.typed else {
                    return false;
                };
                if request != id {
                    return false;
                }
                range.typed = match result {
                    Ok(resolved) => TypedRevset::Resolved {
                        commits: commits(resolved),
                        selected: 0,
                    },
                    Err(error) => TypedRevset::Invalid(ErrorChain(&error).to_string()),
                };
                // The `enter` that waited for the rows picks now, as the key would have.
                if picks {
                    self.pick();
                }
            }
        }

        true
    }

    /// Takes the workspaces that a worker listed, unless the picker closed.
    pub(super) fn workspaces_listed(&mut self, result: Result<Vec<WorkspaceSummary>, WorkspacesError>) {
        if let Some(PickerState::Workspace(picker)) = self.picker_mut() {
            picker.listed(result.map_err(|error| ErrorChain(&error).to_string()));
        }
    }

    /// Takes the branches that a worker listed, unless the picker closed.
    pub(super) fn branches_listed(&mut self, result: Result<Vec<Branch>, ResolveError>) {
        if let Some(PickerState::Branch(picker)) = self.picker_mut() {
            picker.listed(result.map_err(|error| ErrorChain(&error).to_string()));
        }
    }

    /// Moves the selection of the open picker's rows.
    pub(super) fn move_in_picker(&mut self, forward: bool) {
        let Some(picker) = self.picker_mut() else {
            return;
        };
        let (selected, count) = picker.selected_mut();
        *selected = if forward {
            (*selected + 1).min(count.saturating_sub(1))
        } else {
            selected.saturating_sub(1)
        };
    }

    /// Picks the selected row of the open picker: reviews the picked workspace, branch or end of the range, and closes
    /// the picker, every list and extend mode, because the tree's selection moves to the picked entry, or to the new
    /// range. Before a worker resolved the typed text of a picker of the range, it waits for the rows that the worker
    /// finds, and keeps the picker open meanwhile.
    pub(super) fn pick(&mut self) {
        let Some(picker) = self.picker_mut() else {
            return;
        };
        if let PickerState::Range(RangePicker {
            typed: TypedRevset::Resolving { picks, .. },
            ..
        }) = picker
        {
            *picks = true;
            return;
        }
        // What the row names, copied out of the picker, so that picking can change the app.
        enum Picked {
            Current,
            End(Revset),
            Branch(String),
            Workspace { name: String, root: Option<PathBuf> },
        }
        let (rows, selected) = picker.rows();
        let picked = rows.into_iter().nth(selected).map(|row| match row {
            PickerRow::Current(_) => Picked::Current,
            PickerRow::Revset { revset, .. } => Picked::End(revset.into()),
            PickerRow::Commit(commit) => Picked::End(commit.change_id.to_string().into()),
            PickerRow::Branch(branch) => Picked::Branch(branch.name.clone()),
            PickerRow::Workspace(workspace) => Picked::Workspace {
                name: workspace.name.clone(),
                root: workspace.root.clone(),
            },
        });
        let end = match picker {
            PickerState::Range(range) => Some(range.end),
            PickerState::Workspace(_) | PickerState::Branch(_) => None,
        };

        match picked {
            None => {
                return self.notify(Warning::NothingToPick);
            }
            Some(Picked::Current) => {}
            Some(Picked::End(revset)) => {
                if let Some(end) = end {
                    self.reviewing.pick_end(end, revset);
                    self.effects.push(Effect::Review(self.reviewing.range()));
                }
            }
            Some(Picked::Branch(name)) => {
                self.reviewing.pick_branch(&name);
                self.effects.push(Effect::Review(self.reviewing.range()));
            }
            Some(Picked::Workspace { name, .. }) if Some(name.as_str()) == self.workspace_name() => {}
            Some(Picked::Workspace { name, root }) => {
                let Some(root) = root else {
                    return self.notify(Warning::UnknownWorkspace(name));
                };
                self.effects.push(Effect::Switch {
                    path: root,
                    range: self.reviewing.range(),
                });
            }
        }

        self.modes.close_overlays();
        self.modes.focus_tree();
    }

    /// The open picker.
    fn picker_mut(&mut self) -> Option<&mut PickerState> {
        match self.modes.input_mut() {
            Some(OverlayState::Picker(picker)) => Some(picker),
            Some(OverlayState::Editor(_) | OverlayState::Search(_)) | None => None,
        }
    }

    /// Filters the open picker's entries by its query after the user changed it, and resolves the query of a picker
    /// of the range, unless it is empty.
    fn picker_query_changed(&mut self) {
        let id = self.requests.next();
        let deadline = self.now.instant + REVSET_DEADLINE;
        match self.picker_mut() {
            Some(PickerState::Workspace(picker)) => picker.filter(),
            Some(PickerState::Branch(picker)) => picker.filter(),
            Some(PickerState::Range(range)) => {
                range.picker.filter();
                let text = range.picker.text();
                range.query_spans = HighlightedRevset::parse(&text, deadline);
                range.typed = if text.trim().is_empty() {
                    TypedRevset::Empty
                } else {
                    TypedRevset::Resolving {
                        request: id,
                        picks: false,
                    }
                };
                if !text.trim().is_empty() {
                    self.resolve_with_id(id, text, Resolving::Query);
                }
            }
            None => {}
        }
    }

    /// Asks a worker for the commits that `revset` names at the stack's operation.
    fn resolve(&mut self, revset: String, purpose: Resolving) {
        let id = self.requests.next();
        self.resolve_with_id(id, revset, purpose);
    }

    fn resolve_with_id(&mut self, id: u64, revset: String, purpose: Resolving) {
        let Some(stack) = &self.stack else { return };
        self.effects.push(Effect::Resolve(Box::new(ResolveRequest {
            id,
            stack: stack.stack.clone(),
            revset: revset.into(),
            purpose,
        })));
    }
}

/// The most commits that a picker lists.
pub(crate) const MAX_PICKER_COMMITS: usize = 50;

/// The most branches that the branch picker lists, which bounds the work of counting their commits.
pub(crate) const MAX_BRANCHES: usize = 200;

/// The longest that parsing a revset for its highlights may take, which a revset of a few words never needs.
pub(super) const REVSET_DEADLINE: Duration = Duration::from_millis(20);

/// A row of a picker's list.
#[derive(Clone, Copy)]
enum Row {
    Current,

    /// The entry at this index in the listing.
    Entry(usize),
}

/// The indices of the `labels` that `query` matches fuzzily, in their order, and the place among them of the best
/// match, the first of those that rank the same.
fn fuzzy_filter<'a>(query: &str, labels: impl IntoIterator<Item = Cow<'a, str>>) -> (Vec<usize>, usize) {
    let pattern = fuzzy_pattern(query);
    let mut matcher = Matcher::new(Config::DEFAULT);
    let mut chars = Vec::new();
    let (indices, scores): (Vec<usize>, Vec<u32>) = labels
        .into_iter()
        .enumerate()
        .filter_map(|(index, label)| Some((index, pattern.score(Utf32Str::new(&label, &mut chars), &mut matcher)?)))
        .unzip();
    let best = scores
        .iter()
        .enumerate()
        .max_by_key(|&(place, score)| (score, std::cmp::Reverse(place)))
        .map_or(0, |(place, _)| place);

    (indices, best)
}

/// The revset that a picker lists before the user types: the recent ancestors of the working-copy commit and the
/// bookmarks.
const LISTING: &str = "ancestors(@, 20) | bookmarks()";
