//! The state of the app and how events change it.
//!
//! # UI as data
//!
//! [`App`] owns all application state and derived domain data. Every user action operates on that data rather than on
//! widgets or rendered text. Domain projections ([`PanelList`], [`ShownComment`], [`SearchProgress`],
//! [`selection::SelectionPath`]) and lazy viewport pane projections in [`crate::view::panes`] give [`crate::view::draw`]
//! and tests the same data-only interface without deriving anything that actions depend on. State that only affects
//! rendering lives in [`crate::view::ViewState`]. Nothing in this module depends on [`crate::view`];
//! [`crate::Session`] is the only layer that connects the two.
//!
//! # Review model
//!
//! Everything [`App`] holds falls into three layers, with dependencies flowing strictly downward:
//!
//! ```text
//!     jj repository (read-only, via `jujuba-repo`)  +  user review data (`jujuba-review` / `jujuba-store`, never pruned)
//!                                                   │
//!                                                   ▼
//!             derived state (diffs, `ReviewProgress`, `CommentPlacements`, `Layout`)
//!                                                   │
//!                                                   ▼
//!                    best-effort cursors (`Selection`, `Scrolls`, `PanelList`)
//! ```
//!
//! The repository is read-only (see [`jujuba_repo`]). Review data (marks, reviewed versions and comments) belongs to
//! individual commits or groups of changes (`ChangeGroup` for combined hunk marks, `ChangeRange` for comments). It is
//! modified only by explicit user actions through [`undo::Review`], and it is never pruned when commits leave the stack
//! or are abandoned (see [`jujuba_store`]).
//!
//! Everything else tied to the repository is derived from jj's current state together with that stored review data,
//! never from past snapshots or prior selection:
//!
//! - [`App::set_stack`] rebuilds the stack model from the latest repository snapshot.
//! - [`progress::ReviewProgress`] computes review counts from the current diffs against [`Marks`].
//! - [`comments`] resolves where stored comments land after rewrites, squashes or renames.
//!
//! Cursors such as [`Selection`] (see [`CommitRange::carry`]) and [`Scrolls`] sit at the bottom. They do their best to
//! stay on the same logical place across reloads, falling back gracefully when it disappears.
//!
//! # Performance
//!
//! Speed is a core requirement rather than an optimisation pass, so every design starts from what it costs. Per-event
//! work in [`App::update`] and per-frame work in [`App::prepare_frame`] stay constant regardless of commit, file,
//! stack or comment count. Heavy work and I/O never run on the UI thread; instead, [`App`] emits [`Effect`]s that
//! [`crate::runtime::Runtime`] performs asynchronously in the background.
//!
//! Derived data is cached by its inputs so each reload rebuilds only what actually changed:
//!
//! - [`ReviewProgress`] caches review counts per commit [`Revision`].
//! - [`CommentPlacements`] caches domain comment attachment per commit independently of split mode.
//! - [`Layout`] caches logical diff rows per commit.
//! - [`FilesPaneCache`] and [`StackPaneCache`] cache pane line indices.
//! - [`content`](crate::content) keeps lightweight [`DiffShape`](crate::content::DiffShape)s for the whole stack while
//!   retaining full [`PreparedDiff`]s only around the selection.
//! - [`syntax`] parses syntax trees and highlights small row chunks around the viewport.
//!
//! When a frame is drawn, [`crate::view::panes`] builds pane rows lazily for only the lines visible on screen. The
//! benchmarks in `crates/core/benches/` measure these costs in release builds.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt, io, mem,
    path::PathBuf,
    process::ExitStatus,
    sync::Arc,
    time::{Duration, Instant},
};

use crossterm::event::{Event as TerminalEvent, KeyCode, KeyEvent, KeyEventKind};
use jujuba_keymap::{Action, Focus, Input, ListKind, Menu, ModeStack, Overlay, Picker, Pressed, VerticalDirection};
use jujuba_model::{ChangeId, CommitId, DiffMode, RepoPath};
use jujuba_outline::{EntryKey, FileLayout, Level, Moved, Movement, Node};
use jujuba_repo::{LoadError, OpenError, RangeEnd, Stack};
use jujuba_review::{Anchor, CommentId, Location, Marks, TextVersion};
use ratatui::layout::{Position, Rect, Size};
use ratatui_textarea::TextArea;

use crate::{
    ReviewRange, TextEditRequest,
    commits::{CommitModel, DiffError, DiffKey, Revision},
    content::{PreparedDiff, SizeLimits},
};

use self::notice::ShownNotice;
pub use self::{
    comment_head::{HeadCheck, HeadStatus, HeadTarget},
    comments::{CommentedRow, Comments, ShownComment, TargetId, open_inline_line},
    coverage::{CoverageItem, CoverageRequest, FoundCoverage},
    diff_scroll::DiffScroll,
    document::{Document, Window},
    documents::{
        CombinedEntryKind, DocumentKey, FilesRequest, FilesSource, ListedCombined, ListedFiles, ListedInterdiff,
        Loading, TraceRequest, trace_combined_files,
    },
    editor::CommentEditor,
    evolution::{EvolutionPlace, EvolutionRequest, MAX_EVOLUTION_ENTRIES, origin_label},
    folds::{FoldRequest, FoldsRequest, FoundFold},
    graph::{COMMIT as GRAPH_COMMIT, ELIDED as GRAPH_ELIDED},
    layout::{Item, Layout, Row},
    list_fields::{ListField, ListSearchFields, comment_place, diff_match_place_and_text},
    lists::{ListItem, PanelList, ReviewTarget},
    notice::{Info, Notice, Warning},
    open::OpenInEditorError,
    panes::{
        FilesLineRef, FilesPaneCache, FilesPaneLines, Panes, Scrolls, SideScroll, StackLineRef, StackPaneCache,
        StackPaneLines,
    },
    pickers::{MAX_BRANCHES, MAX_PICKER_COMMITS, PickerRow, PickerState, ResolveRequest, Resolving, TypedRevset},
    placement::{CommentPlacements, Under},
    progress::{CommitProgress, ReviewProgress},
    pulse::Pulse,
    reviewing::Reviewing,
    revset::HighlightedRevset,
    search::{
        MAX_MATCHES, MatchText, NodeRef, PreviewStatus, SearchCommit, SearchHistory, SearchKind, SearchMatch,
        SearchPattern, SearchProgress, SearchPrompt, SearchRequest, SearchResults, SearchTarget, Source, TextMatch,
        fuzzy_pattern,
    },
    selection::{CommitRange, Depth, Inside, Keys, Nodes, PathStep, SavedSelection, Selection},
    syntax::{
        CHUNK_ROWS, ChunkKey, ChunkRef, ChunkSpans, FileKey, FileTrees, HighlightRequest, NoSemantic, ParseRequest,
        PlainReason, SemanticRequest, SemanticStatus,
    },
};

/// How many characters of a change ID the app shows, unless its shortest unique prefix is longer.
pub const CHANGE_ID_LEN: usize = 4;

mod anchor;
pub mod availability;
mod comment_head;
mod comment_levels;
mod comments;
mod complete;
mod coverage;
mod diff_scroll;
mod document;
mod documents;
mod editor;
mod evolution;
mod folders;
mod folds;
mod graph;
mod layout;
mod list_fields;
pub mod lists;
mod marks;
mod mouse;
pub mod notice;
mod open;
mod panes;
mod pickers;
mod placement;
mod progress;
mod pulse;
mod reviewing;
mod revset;
pub mod search;
pub mod selection;
mod stack;
mod startup;
mod syntax;
pub mod text;
mod undo;

/// The app's state.
pub struct App {
    workspace: WorkspaceState,

    /// What is under review, which the pickers change.
    reviewing: Reviewing,

    /// What the shown stack reviews, which a failed load of another range goes back to.
    shown_stack_review: Option<Reviewing>,

    limits: SizeLimits,

    /// Whether the terminal draws 24-bit colours, which the pulses of changes fade through.
    truecolor: bool,

    /// The pulses of the nodes that a reload changed, while they fade.
    pulses: pulse::Pulses,

    /// The directory under which the database of the review is.
    state_dir: PathBuf,

    /// Generates the IDs of new comments.
    new_comment_id: fn() -> CommentId,

    /// The stack under review, and what the app made of it.
    stack: Option<stack::StackModel>,

    /// The number of the stack under review, which grows with each new stack, so that results for an older stack can
    /// be told apart.
    generation: u64,

    /// The error of the last load of the stack, while no load succeeded after it.
    load_error: Option<LoadError>,

    /// The message of a task of the runtime that panicked.
    task_failure: Option<String>,

    /// The one selection, which the keys, the lists and the mouse move, and which the panes show.
    selection: Selection,

    /// The stack's document, which the files and diff panes show for one commit.
    stack_document: Document,

    /// The documents that a worker lists, of ranges of several commits and of versions of a commit, which the files
    /// and diff panes show instead of the stack's document.
    documents: documents::Documents,

    /// The evolutions of the commits whose versions the app shows or may show next.
    evolutions: evolution::Evolutions,

    requests: RequestIds,

    /// The syntax trees and highlights around the visible rows.
    highlighting: syntax::Highlighting,

    /// The last search, whose matches the search list shows.
    search: Option<search::Search>,

    /// The queries that the user searched, which the search prompt steps through.
    search_history: SearchHistory,

    /// Whether a search waits for the document of what it looks through, or for its tree, to search it once it is
    /// ready.
    search_waits: bool,

    /// The texts of the rows of the list that a search looked through last, with the fingerprint of what the rows
    /// showed, so that a search of the same rows, such as of each query that the user types, doesn't format them again.
    list_sources: Option<(u64, Arc<[search::Source]>)>,

    /// Whether the start still selects the commit of the first unreviewed item, as the [startup] module describes.
    selects_first_unreviewed: bool,

    store: StoreState,
    marks: Marks,

    /// The changes whose marks the app asked the store for, which it doesn't ask for again. Their marks are loaded
    /// once [`Marks::of`] has them.
    mark_requests: HashSet<ChangeId>,

    comments: Comments,
    comment_head: comment_head::CommentHead,

    /// The changes that the review names, whose marks or comments count for the commits that jj rewrote them into
    /// when the stack lacks them: those of the comments and those with marks.
    named_changes: Arc<HashSet<ChangeId>>,

    /// The changes that jj rewrote into the commits of the stack, as `jj squash` does, each with the changes of the
    /// commits that it went into, of the changes that the review names. It stays as it was for an older stack until
    /// a worker found it for the current one.
    rewritten: HashMap<ChangeId, Vec<ChangeId>>,

    /// Whether a worker looks for the changes that jj rewrote into the current stack.
    awaits_rewrites: bool,

    /// The carried files of the commits of the stack that `rewritten` names, which the app found or looks for, by
    /// change.
    folds: HashMap<ChangeId, folds::Fold>,

    /// Active and pending coverage entries for stored combined marks in the current stack.
    coverage: coverage::Coverage,

    /// Bumps whenever combined hunk marks change, so combined document progress refreshes even before stack progress
    /// changes.
    combined_marks_revision: Revision,

    /// Bumps only when the set of `(ChangeGroup, RepoPath)` keys with combined marks changes (a key is newly created,
    /// emptied, or loaded from the store), so `App::update_coverage` stays O(1) while marking additional hunks of an
    /// already-active file.
    combined_keys_revision: Revision,

    /// The review actions that `u` undoes, the last one last.
    undo: undo::UndoStack,

    /// The clipboard request in flight and the yanks waiting for it to finish.
    yanks: comments::Yanks,

    /// The progress of the review, per commit.
    progress: ReviewProgress,

    /// The stack document revision used for progress and the unreviewed list.
    counted_stack_revision: Revision,

    /// The changes whose marks changed or loaded since the progress was computed.
    marks_changed: HashSet<ChangeId>,

    /// The open modes: the open lists and the state of the open overlay.
    modes: ModeStack<lists::OpenList, OverlayState>,

    /// The scope whose selection's anchor is locked so that movements extend its range, if any.
    ///
    /// Moving focus to another pane or list clears it, because each pane and each open list holds a range of its own.
    /// Verbs that act on the selection clear it as well, while keeping the range selected.
    extending: Option<ExtendScope>,

    /// The external edit whose result still applies to the focused input.
    pending_text_edit: Option<u64>,

    /// The keys that the user pressed while a worker listed the files of the document whose rows the keys move, which
    /// act once it has them, in order, so that a key such as `%` in the files pane acts on all of them.
    held_keys: VecDeque<KeyEvent>,

    /// The comment that the next `cd` deletes, which the panes highlight, as the app last found it.
    next_deleted: Option<comment_levels::NextDeleted>,

    /// The place of each kind of list, and what the list panel shows.
    lists: lists::Lists,

    /// The descriptions and hunks of the stack that aren't reviewed, in review order, which the unreviewed list shows.
    unreviewed: lists::Unreviewed,

    view_options: ViewOptions,

    /// The scroll position of each pane.
    scrolls: Scrolls,

    /// Bounded cache of wrapped diff-row visual heights.
    diff_height_cache: diff_scroll::DiffHeightCache,

    /// Bumps whenever `file.full` is attached or evicted without changing a commit's revision, so
    /// [`diff_height_cache`](Self::diff_height_cache) invalidates cleanly.
    full_diffs_revision: Revision,

    /// The changes of how far the panes are scrolled sideways that the app asks the view for, which the host takes
    /// after each event.
    side_scrolls: Vec<SideScroll>,

    stack_pane: StackPaneCache,
    files_pane: FilesPaneCache,

    /// A message for the user, which the statusline shows for a few seconds.
    notice: Option<ShownNotice>,

    /// The size of the terminal in the last frame.
    size: Size,

    /// The areas of the panes on a screen of `size`, as `view_options` shows them.
    panes: Panes,

    /// Whether the state changed since the last frame.
    needs_redraw: bool,

    /// The time of the last frame, which tells what changed with the time since.
    drawn_at: Instant,

    /// The effects that the event being handled, or the frame being prepared, asks for.
    effects: Vec<Effect>,

    /// The time of the event that the app handles, or of the frame that it prepares.
    now: Now,

    /// What was under review when the app last highlighted the revsets of the range, which the stack pane's
    /// header names, and their spans with the syntax highlighted.
    range_spans: Option<(Reviewing, HighlightedRevset)>,
}

impl App {
    /// Returns the app, started at `now`, and the effects that start loading the stack of `review_range`.
    /// `new_comment_id` generates the IDs of new comments, and `truecolor` says whether the terminal draws 24-bit
    /// colours.
    pub fn new(
        review_range: ReviewRange,
        limits: SizeLimits,
        truecolor: bool,
        state_dir: PathBuf,
        new_comment_id: fn() -> CommentId,
        now: Now,
    ) -> (Self, Vec<Effect>) {
        let reviewing = match review_range {
            ReviewRange::Range { base, head } => Reviewing::new(base, head),
            ReviewRange::Branch(name) => Reviewing::branch(&name),
        };
        let range = reviewing.range();
        let app = Self {
            workspace: WorkspaceState::Opening,
            reviewing,
            shown_stack_review: None,
            selects_first_unreviewed: true,
            limits,
            truecolor,
            pulses: pulse::Pulses::default(),
            state_dir,
            new_comment_id,
            stack: None,
            generation: 0,
            load_error: None,
            task_failure: None,
            selection: Selection::Empty,
            stack_document: Document::default(),
            documents: documents::Documents::default(),
            evolutions: evolution::Evolutions::default(),
            requests: RequestIds::default(),
            highlighting: syntax::Highlighting::default(),
            search: None,
            search_history: SearchHistory::default(),
            search_waits: false,
            list_sources: None,
            store: StoreState::Opening,
            marks: Marks::default(),
            mark_requests: HashSet::new(),
            comments: Comments::default(),
            comment_head: comment_head::CommentHead::default(),
            named_changes: Arc::default(),
            rewritten: HashMap::new(),
            awaits_rewrites: false,
            folds: HashMap::new(),
            coverage: coverage::Coverage::default(),
            combined_marks_revision: Revision::default(),
            combined_keys_revision: Revision::default(),
            undo: undo::UndoStack::default(),
            yanks: comments::Yanks::default(),
            progress: ReviewProgress::default(),
            counted_stack_revision: Revision::default(),
            marks_changed: HashSet::new(),
            modes: ModeStack::default(),
            extending: None,
            pending_text_edit: None,
            held_keys: VecDeque::new(),
            next_deleted: None,
            lists: lists::Lists::default(),
            unreviewed: lists::Unreviewed::default(),
            view_options: ViewOptions {
                split: SplitMode::Auto,
                wrap: true,
                folds: jujuba_outline::Folds::default(),
                diff_mode: DiffMode::default(),
            },
            scrolls: Scrolls::default(),
            diff_height_cache: diff_scroll::DiffHeightCache::default(),
            full_diffs_revision: Revision::default(),
            side_scrolls: Vec::new(),
            stack_pane: StackPaneCache::default(),
            files_pane: FilesPaneCache::default(),
            notice: None,
            size: Size::default(),
            panes: Panes::default(),
            needs_redraw: true,
            drawn_at: now.instant,
            effects: Vec::new(),
            now,
            range_spans: None,
        };

        (app, vec![Effect::Review(range)])
    }

    /// Updates the state with `event`, which happened at `now`, and returns the effects that it asks for.
    ///
    /// Performs no I/O and keeps work constant regardless of stack, commit, file or comment count; any heavy work
    /// leaves as an [`Effect`] for [`crate::runtime::Runtime::perform`].
    pub fn update(&mut self, event: Event, now: Now) -> Vec<Effect> {
        self.now = now;
        let is_key = matches!(event, Event::Terminal(TerminalEvent::Key(_)));
        let is_input = matches!(event, Event::Terminal(_));
        let is_new_stack = matches!(event, Event::StackLoaded(_));
        let is_wake = matches!(event, Event::Wake);
        // The texts that a search looks through change with a new stack and a new listing of a document's files.
        let changes_sources = matches!(event, Event::StackLoaded(_) | Event::FilesListed { .. });
        let selection_before = is_input.then(|| self.selection.clone());
        let list_before = is_input.then(|| self.list_panel_kind());
        // A wake does the work that waited for the time, but asks for a frame only if what it shows changed with the
        // time, and a listing asks for one only if what it listed shows.
        let mut redraws = true;
        // An event that changes nothing, such as a mouse move or the result of a request that a newer one replaced,
        // asks for no frame and no work.
        let changed = match event {
            Event::Wake => {
                redraws = self.woken();

                true
            }
            Event::Terminal(TerminalEvent::Key(key)) => {
                self.key(key);

                true
            }
            Event::Terminal(TerminalEvent::Paste(text)) => {
                self.begin_input();
                self.paste(&text);

                true
            }
            Event::Terminal(TerminalEvent::Mouse(event)) => self.mouse(event),
            Event::Terminal(TerminalEvent::Resize(..)) => true,
            Event::Terminal(TerminalEvent::FocusGained | TerminalEvent::FocusLost) => false,
            Event::Terminate => {
                self.effects.push(Effect::Quit);

                true
            }

            Event::WorkspaceOpened(Ok(workspace)) => {
                // All workspaces of a repository share its review. The directory per repository mirrors jj's
                // `repos/<config ID>/` beside its user config.
                let database = self
                    .state_dir
                    .join("jujuba")
                    .join("repos")
                    .join(workspace.config_id.to_string())
                    .join("review.db");
                self.effects.push(Effect::OpenStore(database));
                self.workspace = WorkspaceState::Open {
                    workspace: workspace.name,
                };

                true
            }
            Event::WorkspaceOpened(Err(error)) => {
                self.workspace = WorkspaceState::Unavailable(error);

                true
            }

            Event::StackLoaded(result) => {
                match *result {
                    // A stack of another range is stale: the worker loaded it before the range changed.
                    Ok(stack) if *stack.range() != self.reviewing.range() => {}
                    Ok(stack) => {
                        self.set_stack(stack);
                        self.shown_stack_review = Some(self.reviewing.clone());
                        self.load_error = None;
                    }
                    Err(LoadFailure {
                        error,
                        still_under_review,
                    }) => self.load_failed(error, still_under_review.as_ref()),
                }

                true
            }
            Event::WatchFailed(error) => {
                self.report(&error);

                true
            }
            Event::Diffed(diffs) => {
                self.set_diffs(diffs);

                true
            }
            Event::HunksTraced { path, versions, hunks } => self.hunks_traced(&path, &versions, hunks),
            Event::Parsed { key, id, result } => self.parsed(key, id, result),
            Event::SemanticDiffed { key, id, result } => self.semantic_diffed(&key, id, result),
            Event::Highlighted { chunk, spans } => self.highlighted(chunk, spans),
            Event::Searched { id, results, done } => self.searched(id, results, done),
            Event::Resolved { id, purpose, result } => self.resolved(id, purpose, result),
            Event::FilesListed { id, result } => {
                let taken = self.files_listed(id, result);
                redraws = taken == Taken::Seen;

                taken != Taken::Dropped
            }
            Event::EvolutionListed { id, result } => {
                let taken = self.evolution_listed(id, result);
                redraws = taken == Taken::Seen;

                taken != Taken::Dropped
            }
            Event::WorkspacesListed(result) => {
                self.workspaces_listed(*result);

                true
            }
            Event::BranchesListed(result) => {
                self.branches_listed(*result);

                true
            }
            Event::Switched(Ok(workspace)) => {
                self.notify(Info::Switched(workspace.name.clone()));
                self.workspace = WorkspaceState::Open {
                    workspace: workspace.name,
                };

                true
            }
            Event::Switched(Err(error)) => {
                self.report(&error);

                true
            }

            Event::ReviewLoaded(result) => {
                self.review_loaded(*result);

                true
            }
            Event::ChangesLoaded(result) => {
                self.changes_loaded(*result);

                true
            }
            Event::StoreFailed(error) => {
                self.report(&error);

                true
            }
            Event::CommentHeadChecked { generation, statuses } => {
                self.comment_head_checked(generation, statuses);

                true
            }
            Event::Located { version, located } => {
                self.located(version, located);

                true
            }
            Event::RewritesFound { generation, result } => {
                self.rewrites_found(generation, result);

                true
            }
            Event::MovedFilesFound { commits, result } => {
                self.moved_files_found(commits, result);

                true
            }
            Event::FoldsFound(found) => {
                self.folds_found(found);

                true
            }
            Event::CoverageFound(found) => {
                self.coverage_found(found);

                true
            }
            Event::TextEdited { id, result } => {
                self.text_edited(id, result);

                true
            }
            // The host cleared the terminal that the editor had, so the next frame draws all of it again.
            Event::FileEditorExited(Ok(())) => true,
            Event::FileEditorExited(Err(error)) => {
                self.report(&error);

                true
            }
            Event::Yanked(result) => {
                self.yanked(result);

                true
            }
            Event::OpenChecked(result) => {
                self.open_checked(result);

                true
            }
            Event::TaskPanicked(message) => {
                self.task_failure = Some(message);

                true
            }
        };
        if !changed {
            return Vec::new();
        }

        let released_keys = self.release_held_keys();

        // The tree must hold the commits of a new stack before anything is derived from the selection, since the new
        // stack may have fewer commits than the indices in the old tree. Other events leave the commits where they
        // are, so their changes wait for the frame, which rebuilds the tree once for a burst of diffs.
        if is_new_stack {
            self.refresh();
        }

        self.search_waits |= changes_sources;
        self.derive();
        self.needs_redraw |= redraws || released_keys;

        if !is_key {
            self.highlighting.is_stale = true;
        }

        // After the user's input, the highlights of the rows that the next frame shows are asked for now rather than
        // when the frame is prepared, so that they can arrive before the frame after it, and the rows show highlighted
        // while the user holds a key down.
        if is_input || released_keys {
            self.refresh();
            // A change of the selection scrolls the panes that view mode scrolled away back to it. A move of the focus
            // to another pane isn't such a change, because it changes no part of the selection.
            let changed = |before: &Selection| {
                before.commits() != self.selection.commits() || before.inside() != self.selection.inside()
            };

            if released_keys || selection_before.as_ref().is_some_and(changed) {
                self.scrolls.free = false;
            }

            if let Some(before) = &selection_before {
                // The panes may show shorter text after the selection changes what they display.
                let changed_commit =
                    || before.commits() != self.selection.commits() || before.entry() != self.selection.entry();

                if changed_commit() {
                    self.side_scrolls.push(SideScroll::Reset(Pane::Files));
                }

                if changed_commit() || before.entries() != self.selection.entries() {
                    self.side_scrolls.push(SideScroll::Reset(Pane::Diff));
                }
            }

            if list_before.is_some_and(|kind_before| kind_before != self.list_panel_kind()) {
                self.side_scrolls.push(SideScroll::Reset(Pane::List));
            }

            self.place_panes();
            self.request_highlights();
        }

        self.animate_pulses(is_wake);
        self.highlight_range();

        mem::take(&mut self.effects)
    }

    /// Brings the derived state up to date before the frame of `area` is drawn at `now`, and asks for the work that it
    /// needs, which [`take_effects`](Self::take_effects) returns.
    ///
    /// Called once per frame by [`crate::Session::draw`] before [`crate::view::draw`]. Each step here refreshes only
    /// caches whose inputs changed (such as [`ReviewProgress`], [`CommentPlacements`], [`Layout`] and [`syntax`]) so
    /// frame preparation stays constant in the size of the stack and repository.
    pub fn prepare_frame(&mut self, area: Rect, now: Now) {
        self.now = now;
        self.drawn_at = now.instant;
        let resized = self.size != area.as_size();
        let anchor = resized.then(|| self.anchor());
        self.size = area.as_size();
        self.lay_out_panes();
        self.refresh();

        if let Some(anchor) = anchor {
            self.keep_anchor(anchor);
        }

        self.derive();
        self.place_panes();
        self.request_highlights();
    }

    /// The effects that preparing the frame asked for, such as the highlights of the rows that came into view.
    pub fn take_effects(&mut self) -> Vec<Effect> {
        mem::take(&mut self.effects)
    }

    /// Whether the state changed since the last frame.
    pub fn needs_redraw(&self) -> bool {
        self.needs_redraw
    }

    /// Asks for a frame, because what it shows changed outside the state, such as a pane that an earlier frame kept.
    pub fn redraw(&mut self) {
        self.needs_redraw = true;
    }

    /// Records that a frame showed the current state.
    pub fn frame_drawn(&mut self) {
        self.needs_redraw = false;
    }

    /// The changes of how far the panes are scrolled sideways that the last events asked the view for, in order.
    pub fn take_side_scrolls(&mut self) -> Vec<SideScroll> {
        mem::take(&mut self.side_scrolls)
    }

    /// The rows that the diff pane shows of its document for the selection.
    pub fn diff_window(&self) -> Window {
        match self.scope(&self.selection) {
            Some(scope) => self.window(&self.selection, scope),
            None => self.stack_document.window_of(self.stack_document.tree.root()),
        }
    }

    /// What has the focus border: the overlay that takes the keys, the list panel while a list has them, or else the
    /// pane whose part of the selection the keys move. Every element that draws a border asks it, so exactly one has
    /// the focus.
    pub fn focused(&self) -> Focused {
        match self.modes.focus() {
            Focus::Overlay(overlay) => Focused::Overlay(overlay),
            Focus::List(_) => Focused::Pane(Pane::List),
            Focus::Tree => Focused::Pane(self.focus_pane()),
        }
    }

    /// The pane whose part of the selection the keys move: the stack pane for the commits, the files pane for the
    /// entries, and the diff pane for the nodes under them.
    pub fn focus_pane(&self) -> Pane {
        match self.selection.depth() {
            Depth::Stack => Pane::Stack,
            Depth::Files => Pane::Files,
            Depth::Diff => Pane::Diff,
        }
    }

    /// The document that the files and diff panes show: the one that the selection names, or else the stack's.
    pub fn document(&self) -> &Document {
        self.scope(&self.selection)
            .map_or(&self.stack_document, |scope| scope.document)
    }

    /// Which document the files and diff panes show, as [`document`](Self::document) finds it.
    pub fn document_key(&self) -> &DocumentKey {
        self.scope(&self.selection)
            .map_or(&DocumentKey::Stack, |scope| scope.key())
    }

    /// The split mode that the diff pane has room to show.
    pub fn diff_layout_mode(&self) -> SplitMode {
        match self.view_options.split {
            SplitMode::Auto if self.panes().body(Pane::Diff).width < MIN_SPLIT_WIDTH => SplitMode::Inline,
            mode => mode,
        }
    }

    /// The revision of the stack's document, which changes whenever any commit or file diff in the stack changes.
    pub fn stack_document_revision(&self) -> Revision {
        self.stack_document.revision()
    }

    /// The commits of the stack under review, newest first.
    pub fn commits(&self) -> &[CommitModel] {
        &self.stack_document.commits
    }

    /// The commit of the stack whose change is `change`, if the stack has it.
    pub fn stack_commit(&self, change: &ChangeId) -> Option<&CommitModel> {
        self.stack_document.commits.get(self.stack.as_ref()?.index_of(change)?)
    }

    /// The range under review as the stack pane's header names it, with its revsets highlighted.
    pub fn range_spans(&self) -> Option<&HighlightedRevset> {
        self.range_spans.as_ref().map(|(_, spans)| spans)
    }

    /// The time of the event that the app handled last, or of the frame that it prepares.
    pub fn now(&self) -> Now {
        self.now
    }

    pub fn limits(&self) -> SizeLimits {
        self.limits
    }

    /// The current selection.
    pub fn selection(&self) -> &Selection {
        &self.selection
    }

    /// Whether movements currently extend the selection of the focused pane or list.
    pub fn is_extending(&self) -> bool {
        self.extending == Some(self.active_scope())
    }

    pub fn modes(&self) -> &ModeStack<lists::OpenList, OverlayState> {
        &self.modes
    }

    pub fn comments(&self) -> &Comments {
        &self.comments
    }

    /// The diff mode that the user chose.
    pub fn diff_mode(&self) -> DiffMode {
        self.view_options.diff_mode
    }

    pub fn progress(&self) -> &ReviewProgress {
        &self.progress
    }

    /// The progress of the commit at `commit` of the document that the files and diff panes show: of a commit of
    /// the stack or of a selection of several commits, or none for an interdiff, whose files belong to no commit of the
    /// stack.
    pub fn document_progress(&self, commit: usize) -> Option<&progress::CommitProgress> {
        match self.scope(&self.selection).and_then(|scope| scope.listed) {
            None => self.progress.commit(commit),
            Some(listed) => listed.progress(),
        }
    }

    pub fn view_options(&self) -> &ViewOptions {
        &self.view_options
    }

    /// The height of the diff pane's body.
    pub fn diff_body_height(&self) -> u32 {
        u32::from(self.panes().body(Pane::Diff).height)
    }

    pub fn area(&self) -> Rect {
        Rect::from((Position::ORIGIN, self.size))
    }

    /// The cells of the graph of the stack pane on the row of the commit at `commit`, of the commits followed by the
    /// base, with the commit's own cell as [`graph::COMMIT`].
    pub fn graph_line(&self, commit: usize) -> &str {
        self.stack.as_ref().map_or("", |stack| stack.graph.line(commit))
    }

    /// The cells of the graph's edges that go on below the row of the commit at `commit`.
    pub fn graph_continuation(&self, commit: usize) -> &str {
        self.stack.as_ref().map_or("", |stack| stack.graph.continuation(commit))
    }

    /// The base commits that the stack pane shows below the review range.
    pub fn shown_base(&self) -> &[jujuba_repo::CommitMetadata] {
        self.stack
            .as_ref()
            .filter(|stack| stack.shows_base)
            .map_or(&[], |stack| stack.stack.base())
    }

    /// The error of the last load of the stack, while the panes show the stack of an earlier load.
    pub fn reload_error(&self) -> Option<ErrorChain<'_>> {
        self.load_error
            .as_ref()
            .filter(|_| self.stack.is_some())
            .map(|error| ErrorChain(error))
    }

    /// The errors that last until their cause goes away: a store that failed to open, or a task that stopped.
    pub fn lasting_errors(&self) -> impl Iterator<Item = String> + '_ {
        let store = (self.store == StoreState::Unavailable).then(|| "The review isn't saved".to_owned());
        let task = self
            .task_failure
            .as_ref()
            .map(|message| format!("A background task stopped: {message}"));

        store.into_iter().chain(task)
    }

    /// The error to show instead of the review, if the review can't be shown.
    pub fn blocking_error(&self) -> Option<&dyn std::error::Error> {
        match &self.workspace {
            WorkspaceState::Unavailable(error) => Some(error),
            WorkspaceState::Opening | WorkspaceState::Open { .. } if self.stack.is_none() => {
                self.load_error.as_ref().map(|error| error as &dyn std::error::Error)
            }
            WorkspaceState::Opening | WorkspaceState::Open { .. } => None,
        }
    }

    /// The name of the workspace under review, once it is open.
    pub fn workspace_name(&self) -> Option<&str> {
        match &self.workspace {
            WorkspaceState::Open { workspace } => Some(workspace),
            WorkspaceState::Opening | WorkspaceState::Unavailable(_) => None,
        }
    }

    pub fn is_loading(&self) -> bool {
        self.stack.is_none() && self.blocking_error().is_none() && self.task_failure.is_none()
    }

    /// Presses `key`, or holds it after the keys held before it while a worker lists the files of the selection's
    /// document, because the key may move through those files. `esc` and the keys that quit act at once and drop the
    /// held keys, so that the user can always leave a listing that takes long.
    fn key(&mut self, key: KeyEvent) {
        let is_waiting =
            !self.held_keys.is_empty() || self.is_listing_selection() || self.held_key_waits_for_diffs(key);
        let leaves = key.kind != KeyEventKind::Release
            && (key.code == KeyCode::Esc
                || self
                    .modes
                    .action(jujuba_keymap::Key::from(key), self.is_extending(), |action| {
                        self.applies(action)
                    })
                    == Some(Action::Quit));

        if is_waiting && !leaves {
            self.held_keys.push_back(key);
        } else {
            self.held_keys.clear();
            self.press(key);
        }
    }

    /// Whether a worker lists the files of the document whose rows the keys move: that of a range of several commits
    /// or of a version of a commit.
    fn is_listing_selection(&self) -> bool {
        self.selection.depth() > Depth::Stack && self.scope(&self.selection).is_some_and(|scope| scope.is_listing())
    }

    /// Presses the held keys, once the document whose rows they move has its files, and returns whether it pressed any.
    fn release_held_keys(&mut self) -> bool {
        if self.held_keys.is_empty() || self.is_listing_selection() {
            return false;
        }

        // The tree takes the files that the worker listed.
        self.refresh();

        let mut pressed = false;
        while !self.is_listing_selection()
            && let Some(&key) = self.held_keys.front()
        {
            if self.held_key_waits_for_diffs(key) {
                break;
            }
            self.held_keys.pop_front();
            self.press(key);
            self.refresh();
            pressed = true;
        }

        pressed
    }

    /// Whether a held type-ahead key (`r`) should wait for a combined search or a combined document's selected diffs
    /// (and their constituent commit diffs) to finish arriving before running, so bursts like `%l%r`, `%l%lrrrr`, or
    /// `s/r` don't race against `DiffState::Pending` or stale search sources.
    fn held_key_waits_for_diffs(&self, key: KeyEvent) -> bool {
        if key.kind == KeyEventKind::Release {
            return false;
        }

        let action = self
            .modes
            .action(jujuba_keymap::Key::from(key), self.is_extending(), |action| {
                self.applies(action)
            });

        if action != Some(Action::ToggleReviewed) {
            return false;
        }

        if self.selection.is_awaiting() {
            return true;
        }

        if let Some(list) = self.list() {
            if list.kind() == ListKind::Search && self.searches_combined() {
                if self.is_combined_search_loading() {
                    return true;
                }

                if let Some((first, doc)) = self.search_combined_document()
                    && let Some(model) = doc.commits.first()
                {
                    let len = model.changes().len();
                    let range_commits = self.commits().get(first..first + len);

                    if !model.has_pending_diffs()
                        && range_commits.is_none_or(|slice| !slice.iter().any(CommitModel::has_pending_diffs))
                    {
                        return false;
                    }

                    return self.combined_nodes_have_pending(model, first, self.combined_search_selected_nodes());
                }
            }

            return false;
        }

        let Some(scope) = self.scope(&self.selection) else {
            return false;
        };
        let Some(listed) = scope.listed else {
            return false;
        };
        let DocumentKey::Combined(range) = listed.key else {
            return false;
        };
        let Some(model) = scope.document.commits.first() else {
            return false;
        };

        let range_commits = self.commits().get(range.first..=range.last);

        if !model.has_pending_diffs()
            && range_commits.is_none_or(|slice| !slice.iter().any(CommitModel::has_pending_diffs))
        {
            return false;
        }

        let tree = &scope.document.tree;

        // Check every entry in the selected entries (which already covers `nodes` in both Files and Diff panes), so
        // bursts like `%l%lrrrrrr` wait for all multi-commit files in the selection to finish diffing before advancing.
        if let Some(entries) = self.selection.entries().filter(|entries| entries.is_in(tree)) {
            return self.combined_nodes_have_pending(model, range.first, entries.nodes(tree));
        }

        self.selection
            .nodes()
            .filter(|nodes| nodes.is_in(tree))
            .is_some_and(|nodes| self.combined_nodes_have_pending(model, range.first, nodes.nodes(tree)))
    }

    fn combined_nodes_have_pending<'t>(
        &self,
        model: &CommitModel,
        first: usize,
        nodes: impl IntoIterator<Item = Node<'t, jujuba_model::HunkId>>,
    ) -> bool {
        let mut seen_entries = HashSet::new();

        nodes.into_iter().any(|node| {
            node.descendants(Level::Entry)
                .chain(node.ancestor(Level::Entry).filter(|_| node.level() > Level::Entry))
                .filter(|entry| seen_entries.insert(entry.id()))
                .any(|entry| self.combined_entry_is_pending(model, first, entry.index_in_parent()))
        })
    }

    pub fn combined_entry_is_pending(&self, model: &CommitModel, first: usize, entry_index: usize) -> bool {
        let combined_pending = model
            .files()
            .get(entry_index)
            .is_some_and(|file| matches!(file.diff, crate::commits::DiffState::Pending));

        if combined_pending {
            return true;
        }

        let commits = self.commits();

        model
            .combined_files()
            .and_then(|files| files.get(entry_index))
            .is_some_and(|combined_file| {
                combined_file.commit_files.iter().any(|source| {
                    commits
                        .get(first + source.commit)
                        .filter(|commit| commit.has_pending_diffs())
                        .and_then(|commit| commit.file(&source.path))
                        .is_some_and(|(_, file)| matches!(file.diff, crate::commits::DiffState::Pending))
                })
            })
    }

    fn press(&mut self, key: KeyEvent) {
        let Some(pressed) = self
            .modes
            .press(key, self.is_extending(), |action| self.applies(action))
        else {
            return;
        };
        let warning = match pressed {
            Pressed::Action(_) => None,
            Pressed::Unavailable { ref actions, .. } => actions
                .iter()
                .find_map(|&action| self.availability(action).err())
                .map(Warning::Unavailable),
            // A text input takes every key that it doesn't map, so the overlay that doesn't map the key shows a panel.
            Pressed::Unmapped(key) if self.modes.overlay().is_some() => Some(Warning::UnmappedInPanel(key)),
            Pressed::Unmapped(key) => Some(Warning::Unmapped(key)),
        };

        self.modes.close_menus_after(&pressed);

        if let Pressed::Action(action) = pressed {
            self.perform(action);
        }

        if let Some(warning) = warning {
            self.notify(warning);
        }
    }

    /// Carries out `action` of the user's input, as a key or the wheel gives it.
    fn perform(&mut self, action: Action) {
        self.begin_input();
        self.act(action);
        self.sync_extending();
        self.finish_recording();
    }

    /// Inserts the pasted `text` in the open text input, if any.
    fn paste(&mut self, text: &str) {
        let Some(input) = self.modes.input_mut() else {
            return;
        };

        // A terminal may send carriage returns for line breaks in a paste.
        let text = if input.accepts_newlines() {
            text.replace("\r\n", "\n").replace('\r', "\n")
        } else {
            text.replace(['\r', '\n'], " ")
        };
        input.textarea_mut().insert_str(text);
        self.input_changed();
    }

    fn input_changed(&mut self) {
        match self.modes.input() {
            Some(OverlayState::Search(_)) => self.preview_search(),
            Some(OverlayState::Picker(_)) => self.picker_query_changed(),
            Some(OverlayState::Editor(_)) | None => {}
        }
    }

    /// Ends the startup, before the app handles the user's input: a key, a click or a paste.
    fn begin_input(&mut self) {
        // A new interaction can close or change the input while the host still has the text.
        self.pending_text_edit = None;
        self.selects_first_unreviewed = false;
        self.refresh();
    }

    /// The scope that movements act on under the overlays: the innermost open list by its opening ID, or else the pane
    /// whose part of the selection the keys move.
    fn active_scope(&self) -> ExtendScope {
        match self.modes.list() {
            Some((_, list)) => ExtendScope::List(list.id),
            None => match self.selection.depth() {
                Depth::Stack => ExtendScope::Stack,
                Depth::Files => ExtendScope::Files,
                Depth::Diff => ExtendScope::Diff,
            },
        }
    }

    /// Locks the selection's anchor on the active scope so that movements extend its range.
    pub fn start_extending(&mut self) {
        self.extending = Some(self.active_scope());
    }

    /// Unlocks the selection's anchor, keeping the range selected.
    pub fn stop_extending(&mut self) {
        self.extending = None;
    }

    /// Clears extending once focus moved away from the scope where it started, and keeps the range selected. Each action
    /// and each event calls it, because keys, clicks, list transitions, reloads and startup can all change the scope.
    fn sync_extending(&mut self) {
        if self.extending.is_some_and(|scope| scope != self.active_scope()) {
            self.extending = None;
        }
    }

    /// Carries out `action`, as a key mapped to it does, with its mode change. The user's input and the steps of the
    /// app, such as one that restores a mode, both act through it.
    fn act(&mut self, action: Action) {
        // Until the store read the review, a change to it would be lost when the review arrives.
        let changes_review = matches!(
            action,
            Action::ToggleReviewed
                | Action::Comment
                | Action::EditComment
                | Action::YankComments
                | Action::DeleteComment
                | Action::Undo
                | Action::Redo
                | Action::OpenMenu(Menu::Comments)
        );
        if changes_review && self.is_store_opening() {
            self.notify(Warning::ReviewLoading);
            return;
        }

        match action {
            Action::Next => self.move_selection(Movement::Next),
            Action::Previous => self.move_selection(Movement::Previous),
            Action::Parent => self.move_selection(Movement::Parent),
            Action::Child => self.move_selection(Movement::Child),
            Action::Root => {
                self.go_to_depth(Depth::Stack);
            }
            Action::Position => self.move_selection(Movement::Position),
            Action::First => self.move_selection(Movement::First),
            Action::Last => self.move_selection(Movement::Last),

            Action::SelectLevel => {
                if self.list().is_some() {
                    self.select_all_in_list();
                } else {
                    self.select_level();
                }
                self.stop_extending();
            }
            Action::ScrollRows(rows) => self.scroll(rows),
            Action::ScrollColumns(columns) => {
                let pane = self.scrolled_pane();
                self.side_scrolls.push(SideScroll::By { pane, columns });
            }
            Action::ScrollPage(direction) => self.scroll_page(direction),
            Action::MoveHalfPage(direction) => self.move_half_page(direction),

            Action::OpenFolder => self.open_folder(),
            Action::CloseFolder => self.close_folder(),

            Action::ToggleReviewed => self.toggle_reviewed(),
            Action::CycleDiffMode => self.cycle_diff_mode(),
            Action::Comment => self.open_editor(),
            Action::EditComment => self.edit_comments(),
            Action::SaveComment => self.save_comment(),
            Action::Align(alignment) => self.align(alignment),
            Action::InsertNewline => {
                if let Some(OverlayState::Editor(editor)) = self.modes.input_mut() {
                    editor.textarea.insert_newline();
                }
            }
            Action::Input(key) => match self.modes.input_mut() {
                Some(OverlayState::Search(_)) => self.input_in_prompt(key),
                Some(input) => {
                    if input.textarea_mut().input(key) {
                        self.input_changed();
                    }
                }
                None => {}
            },
            Action::OpenPicker(Picker::Base) => self.open_range_picker(RangeEnd::Base),
            Action::OpenPicker(Picker::Head) => self.open_range_picker(RangeEnd::Head),
            Action::OpenPicker(Picker::Workspace) => self.open_workspace_picker(),
            Action::OpenPicker(Picker::Branch) => self.open_branch_picker(),
            Action::Pick => self.pick(),
            Action::OpenSearchPrompt => self.open_search_prompt(),
            Action::RunSearch => self.run_search(),
            Action::ToggleSearchKind => self.toggle_search_kind(),
            Action::OpenList(ListKind::Search) => self.open_search_list(),
            Action::YankComments => self.yank_comments(),
            Action::DeleteComment => self.delete_comments(),
            Action::Undo => self.undo(),
            Action::Redo => self.redo(),

            Action::OpenList(kind @ (ListKind::Comments | ListKind::Unreviewed)) => self.open_list(kind),
            Action::GoToItems => self.modes.close_lists(),

            Action::CycleSplitMode => {
                self.view_options.split = match self.view_options.split {
                    SplitMode::Auto => SplitMode::Inline,
                    SplitMode::Inline => SplitMode::Split,
                    SplitMode::Split => SplitMode::Auto,
                };
            }
            Action::ToggleWrap => {
                let anchor = self.anchor();
                self.view_options.wrap = !self.view_options.wrap;

                if self.view_options.wrap {
                    self.side_scrolls.push(SideScroll::Reset(Pane::Diff));
                } else {
                    self.scrolls.reset_diff_sub_row();
                }

                self.keep_anchor(anchor);
            }
            Action::ToggleFileTree => {
                let folds = &mut self.view_options.folds;
                folds.set_layout(match folds.layout() {
                    FileLayout::Flat => FileLayout::Tree,
                    FileLayout::Tree => FileLayout::Flat,
                });
            }

            Action::Extend => self.start_extending(),
            Action::OpenMenu(menu) => self.modes.open_menu(menu),
            Action::OpenView => self.modes.open_view(),
            // The comment editor drops the changes to the comment, and the search prompt drops its query.
            Action::Close => drop(self.modes.close()),
            Action::StopExtending => self.stop_extending(),
            Action::Leave => {
                if self.list().is_some() {
                    self.leave_list();
                } else {
                    self.show_full_commit();
                }
            }
            Action::OlderVersion => self.walk_entries(self.older_entry()),
            Action::NewerVersion => self.walk_entries(self.newer_entry()),
            Action::ReviewedVersion => self.walk_entries(self.reviewed_version()),
            Action::FullCommit => self.show_full_commit(),

            Action::Suspend => self.effects.push(Effect::Suspend),
            Action::Quit => self.effects.push(Effect::Quit),

            Action::OpenInEditor => self.open_in_editor(),
        }
    }

    /// Moves by `movement` what the keys move: the open picker's row, or else the innermost open list's cursor, which
    /// moves the selection, or else the selection.
    fn move_selection(&mut self, movement: Movement) {
        if let Some(OverlayState::Picker(_)) = self.modes.input() {
            return self.move_in_picker(movement == Movement::Next);
        }
        if self.list().is_some() {
            if self.go_in_list(movement, true) == Some(Moved::Wrapped) {
                self.notify(Info::Wrapped("list"));
            }
            return;
        }

        if self.go(movement, self.is_extending()) == Moved::Wrapped {
            let head = self
                .scope(&self.selection)
                .map(|scope| self.selection.head_in(scope).node());
            // What the movement went around: the rows of a pane at its top level, or else the node that holds the
            // head. At the top level of the diff pane, the movements go through the hunks of all the selected entries.
            // The lines of a description's hunk are the description's.
            let parent = head.filter(|head| head.level() > Level::Hunk).and_then(Node::parent);
            let around = match self.selection.depth() {
                Depth::Stack => "stack",
                Depth::Files => "files",
                Depth::Diff => match parent.map(|parent| (parent.key(), parent.parent().map(Node::key))) {
                    Some((
                        jujuba_outline::Key::Hunk(_),
                        Some(jujuba_outline::Key::Entry(EntryKey::Description(_))),
                    )) => "description",
                    Some((jujuba_outline::Key::Hunk(_), _)) => "hunk",
                    Some((jujuba_outline::Key::Line(_) | jujuba_outline::Key::Token(_), _)) => "line",
                    _ => "diff",
                },
            };
            self.notify(Info::Wrapped(around));
        }
    }

    /// Scrolls the pane with the focus by its height in `direction`.
    fn scroll_page(&mut self, direction: VerticalDirection) {
        let page = self.panes().body(self.scrolled_pane()).height;
        self.scroll(direction.row_offset(page.max(1)));
    }

    /// Does the work that waited for the time, and returns whether what the frame shows changed with the time since
    /// the last frame: a pulse faded, a notice expired, or a search or the listing of an evolution started to take long
    /// enough that the statusline says so.
    fn woken(&mut self) -> bool {
        let notice_expired = self.drop_expired_notice();
        let since = self.drawn_at;

        notice_expired || self.pulses_fade() || self.search_turned_slow(since) || self.evolution_turned_loading(since)
    }

    /// Brings the trees, the layouts of the documents, the selection and the progress up to date with the stack, the
    /// diffs, the comments and the marks, rebuilding only what changed.
    fn refresh(&mut self) {
        // What the panes show keeps its rows when the tree or the layouts change below it.
        let anchor = self.anchor();
        let tree_rebuilt = self.stack_document.rebuild_tree();

        // Comments must be placed for the current stack before placements, layouts, order and lists read their indices.
        self.comment_head.reset_for(self.generation);
        self.place_comments();

        let placements_changed = self.stack_document.update_placements(Some(&self.comments));
        let split = self.diff_layout_mode();
        self.stack_document.update_layout(Some(&self.comments), split);
        self.update_coverage();
        let commits = &self.stack_document.commits;

        if placements_changed || self.comments.order_is_stale() {
            self.comments.refresh_order(commits, &self.stack_document.placements);
        }

        let revision = self.stack_document.revision();

        if self.counted_stack_revision != revision || !self.marks_changed.is_empty() {
            let marks_changed = mem::take(&mut self.marks_changed);
            self.progress.update(commits, &self.marks, &marks_changed);
            self.unreviewed.update(
                &self.stack_document.tree,
                commits,
                &self.marks,
                &self.progress,
                &marks_changed,
            );
            self.counted_stack_revision = revision;
        }

        self.carry_lists();
        let documents_rebuilt = self.refresh_documents();
        // A file's hunks can be traced once its diff and those of its commit files are ready, which rebuilds the trees.
        if tree_rebuilt || documents_rebuilt {
            self.trace_hunks();
        }

        self.resolve_insides();
        self.open_folders_around_selection();
        self.keep_anchor(anchor);
    }

    /// Brings the state that follows from the stack's tree, the selection and the workers' results up to date, and asks
    /// the workers for what it needs: the next steps of the start, the searches, the comments' places, the full diffs
    /// around the selected commit and the documents, and closes extend mode if the focus moved. Both `update` and
    /// `prepare_frame` call it, `update` so that the next event finds the state that this one led to, and
    /// `prepare_frame` after it rebuilt the tree.
    fn derive(&mut self) {
        self.advance_startup();

        if self.search_waits {
            self.search_again();
        }

        self.comment_head.reset_for(self.generation);
        self.place_comments();
        self.check_comment_head();
        self.yank_checked_comments();
        self.find_next_deleted();
        self.update_full_diffs();
        self.update_documents();
        self.sync_extending();
    }

    /// Highlights the revsets of the range under review once it changed, so that a frame doesn't parse them.
    fn highlight_range(&mut self) {
        if self
            .range_spans
            .as_ref()
            .is_some_and(|(reviewing, _)| *reviewing == self.reviewing)
        {
            return;
        }

        let revsets = format!(
            "{}..{}",
            self.reviewing.end(RangeEnd::Base),
            self.reviewing.end(RangeEnd::Head)
        );
        let spans = HighlightedRevset::parse(&revsets, self.now.instant + pickers::REVSET_DEADLINE);
        self.range_spans = Some((self.reviewing.clone(), spans));
    }
}

/// The time of an event or a frame, which the host reads from the clock once and passes in, so that the app and the
/// view never read the clock themselves.
#[derive(Clone, Copy, Debug)]
pub struct Now {
    /// The time for durations, such as how long the diff pane has waited.
    pub instant: Instant,

    /// The time of day, for the dates that the panes show relative to it.
    pub timestamp: jiff::Timestamp,
}

impl Now {
    /// Reads the system's clock.
    pub fn read() -> Self {
        Self {
            instant: Instant::now(),
            timestamp: jiff::Timestamp::now(),
        }
    }
}

/// Work that [`App::update`] and [`App::prepare_frame`] ask the runtime to do. The runtime sends the results back as
/// [`Event`]s.
#[derive(Debug)]
pub enum Effect {
    /// Review the commits of this range: load its stack, and keep it up to date.
    Review(jujuba_repo::Range),

    /// Send [`Event::Wake`] after this long, so that the app does what waits for the time, such as saying that a search is
    /// still running. The app isn't idle until the timer fires.
    WakeAfter(Duration),

    /// Send [`Event::Wake`] after this long, as [`WakeAfter`](Self::WakeAfter) does, but the app counts as idle while
    /// the timer waits, because the frame that it asks for only takes something off the screen, such as a notice that
    /// expired. So a host that drives the app until it is idle, such as a test, still finds the notice on the screen.
    RedrawAfter(Duration),

    /// Prepare the diffs that these requests ask for, of a new stack or of a document whose files a worker listed.
    Diffs(Vec<DiffRequest>),

    TraceHunks(Box<TraceRequest>),

    /// Diff the files of the commit at this index of the stack first, and then those of the commits nearest to it.
    DiffFirst(usize),

    /// Drop the requests of diffs of these versions that no worker took yet.
    ForgetDiffs(HashSet<DiffKey>),

    /// Find comments in a new version of their text.
    Locate(Box<LocateRequest>),

    CheckCommentHead(Box<HeadCheck>),

    /// Find the changes that jj rewrote into the commits of a stack.
    FindRewrites(Box<RewritesRequest>),

    /// Find the files that moved from one commit to a commit of a stack.
    FindMovedFiles(Box<MovedFilesRequest>),

    /// Find the carried files of commits of a stack that jj folded other changes into.
    FindFolds(Box<FoldsRequest>),

    /// Resolve active combined-mark coverage in a stack.
    FindCoverage(Box<CoverageRequest>),

    Parse(Box<ParseRequest>),
    SemanticDiff(Box<SemanticRequest>),
    Search(Box<SearchRequest>),
    Resolve(Box<ResolveRequest>),
    ListWorkspaces(Box<Stack>),
    ListBranches(Box<Stack>),
    ListFiles(Box<FilesRequest>),
    ListEvolution(Box<EvolutionRequest>),

    /// Review `range` in the workspace at `path` instead.
    Switch {
        path: PathBuf,
        range: jujuba_repo::Range,
    },

    Highlight(Box<HighlightRequest>),

    /// Drop these trees on a worker, because dropping a large tree takes milliseconds.
    DropTrees(Vec<Arc<FileTrees>>),

    /// Open the database at this path, and read the review of the repository.
    OpenStore(PathBuf),

    /// Read the marks of these changes.
    LoadChanges(Vec<ChangeId>),

    Write(jujuba_store::Write),

    /// Put this text on the clipboard.
    Yank(String),

    /// Let the user edit this text in `$EDITOR`.
    EditText(TextEditRequest),

    /// Find the selected file or line in the working copy.
    CheckOpen(Box<open::OpenRequest>),

    /// Open the working-copy file at the resolved line in `$EDITOR`.
    OpenFile {
        path: PathBuf,
        line: u32,
    },

    /// Stop the process until the shell continues it.
    Suspend,

    Quit,
}

/// A request to prepare the diff of the versions `key` of the file at `path`, in the commit at index `commit` of the
/// stack, which decides when the workers get to it.
#[derive(Debug)]
pub struct DiffRequest {
    pub key: DiffKey,
    pub path: RepoPath,
    pub commit: usize,
}

/// A request to find the comments with `anchors` in the version `version` of their text, which the worker reads.
#[derive(Debug)]
pub struct LocateRequest {
    pub kind: TextKind,
    pub version: TextVersion,
    pub anchors: Vec<(TargetId, Anchor)>,
}

/// What a text is, which tells where the text of an anchor's version is.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TextKind {
    /// A commit's description, whose version is its text.
    Description,

    /// A version of the file at this path, whose version is its content ID.
    File(RepoPath),
}

/// A request to find which of the changes `changes` jj rewrote into the commits of `stack`, the stack of
/// `generation`.
#[derive(Debug)]
pub struct RewritesRequest {
    pub generation: u64,
    pub stack: Stack,
    pub changes: Arc<HashSet<ChangeId>>,
}

/// A request to find the files that moved between the commits of `commits`, the second of which is at `index` of
/// `stack`.
#[derive(Debug)]
pub struct MovedFilesRequest {
    pub stack: Stack,
    pub commits: CommitPair,
    pub index: usize,
}

/// A commit that comments were written on, `from`, and a commit of a stack, `to`, between which files may have moved.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CommitPair {
    pub from: CommitId,
    pub to: CommitId,

    /// The generation of the stack, if `to` shows a snapshot of the working copy, or a rebase onto one, rather than
    /// the files that jj recorded: such a commit's files change without its ID, so each stack has its own pair.
    pub snapshot: Option<u64>,
}

/// What the app changed with a worker's result.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Taken {
    /// Nothing, because the app dropped the result's request.
    Dropped,

    /// What no frame shows yet, such as the evolution of a commit that the app lists before the user asks for it.
    Unseen,

    /// What the next frame shows.
    Seen,
}

/// Something that happened, which the app reacts to.
#[derive(Debug)]
pub enum Event {
    /// The time that the app asked to wait for passed. The app draws a frame only if what it shows changed with the
    /// time.
    Wake,

    /// The terminal reported a key, a mouse event, a resize or a paste.
    Terminal(TerminalEvent),

    /// The host was asked to end the app, for example by a signal.
    Terminate,

    /// The workspace opened, or failed to.
    WorkspaceOpened(Result<WorkspaceInfo, OpenError>),

    /// A stack of the range under review was loaded, or failed to load. Each new stack replaces the one before, and
    /// the stacks arrive in the order in which the repository changed.
    StackLoaded(Box<Result<Stack, LoadFailure>>),

    /// The watcher of the workspace failed, so the app may miss changes until the next reload.
    WatchFailed(jujuba_repo::WatchError),

    /// Workers prepared the diffs of two versions of files, by their versions, or failed to, or the cache had them.
    /// The runtime sends the diffs that the cache has for one request together, and joins those of a burst, so that
    /// the app derives its state once for all of them.
    Diffed(Vec<(DiffKey, Result<Arc<PreparedDiff>, DiffError>)>),

    /// A worker traced the commits that changed each hunk of the file at `path` of a range of several commits, by their
    /// indices among the file's commit files, through the diffs of `versions`: those of the file in the range, then
    /// those of its commit files.
    HunksTraced {
        path: RepoPath,
        versions: Vec<DiffKey>,
        hunks: Vec<Vec<usize>>,
    },

    /// A worker parsed the versions of a file for the parse request `id`, or found why the file shows as plain text.
    Parsed {
        key: FileKey,
        id: u64,
        result: Result<Arc<FileTrees>, PlainReason>,
    },

    /// A worker computed the semantic diff of the file `key` for the request `id`, or found why it can't.
    SemanticDiffed {
        key: FileKey,
        id: u64,
        result: Result<Arc<jujuba_semantic::SemanticHighlights>, NoSemantic>,
    },

    /// A worker highlighted the rows of a chunk.
    Highlighted { chunk: ChunkKey, spans: Arc<ChunkSpans> },

    /// A worker found these matches of the search request `id` so far.
    Searched {
        id: u64,
        results: SearchResults,

        /// Whether the worker scanned every source that can add to the first `MAX_MATCHES` matches.
        done: bool,
    },

    /// The jj task opened another workspace to review, or failed to.
    Switched(Result<WorkspaceInfo, OpenError>),

    /// A worker listed the workspaces of the repository, or failed to.
    WorkspacesListed(Box<Result<Vec<jujuba_repo::WorkspaceSummary>, jujuba_repo::WorkspacesError>>),

    /// A worker listed the branches of the local bookmarks, or failed to.
    BranchesListed(Box<Result<Vec<jujuba_repo::Branch>, jujuba_repo::ResolveError>>),

    /// A worker listed the files of the document of the request `id`, or failed to.
    FilesListed {
        id: u64,
        result: Result<ListedFiles, jujuba_repo::BackendError>,
    },

    /// A worker listed the evolution entries of a commit for the request `id`, or failed to.
    EvolutionListed {
        id: u64,
        result: Result<jujuba_repo::ListedEvolution, jujuba_repo::EvolutionError>,
    },

    /// A worker resolved the revset of the request `id` for a picker of the range, or failed to.
    Resolved {
        id: u64,
        purpose: Resolving,
        result: Result<Vec<jujuba_repo::CommitMetadata>, jujuba_repo::ResolveError>,
    },

    /// The store opened and read the review of the repository, or failed to.
    ReviewLoaded(Box<Result<StoredReview, jujuba_store::Error>>),

    /// The store read the marks of the changes that the app asked for.
    ChangesLoaded(Box<Result<ChangesReview, jujuba_store::Error>>),

    /// The store failed to apply a write.
    StoreFailed(jujuba_store::Error),

    /// The locations of comment targets in the diff at the selected review head.
    CommentHeadChecked {
        generation: u64,
        statuses: Vec<(TargetId, HeadStatus)>,
    },

    /// A worker located comments in `version` of their text. A comment without a location is one whose search failed.
    Located {
        version: TextVersion,
        located: Vec<(TargetId, Option<Location>)>,
    },

    /// A worker found the changes that jj rewrote into the commits of the stack of `generation`, each with the change
    /// of a commit that it went into, or failed to.
    RewritesFound {
        generation: u64,
        result: Result<Vec<(ChangeId, ChangeId)>, jujuba_repo::RewritesError>,
    },

    /// A worker found the files that moved between the commits of `commits`, as their paths in the two commits, or
    /// failed to.
    MovedFilesFound {
        commits: CommitPair,
        result: Result<Vec<(RepoPath, RepoPath)>, jujuba_repo::BackendError>,
    },

    /// A worker found the carried files of commits of the stack that jj folded other changes into, or failed to.
    FoldsFound(Vec<FoundFold>),

    /// A worker resolved active combined-mark coverage in the stack.
    CoverageFound(Vec<FoundCoverage>),

    /// The external editor closed, with the new text of the input.
    TextEdited {
        id: u64,
        result: Result<String, EditorError>,
    },

    /// The editor that opened a file of the workspace exited, or failed to start.
    FileEditorExited(Result<(), EditorError>),

    /// The host put the text of [`HostRequest::Yank`](crate::HostRequest::Yank) on the system's clipboard, or failed
    /// to.
    Yanked(Result<(), YankError>),

    /// A worker found the file and line that `o` opens, or why the selection can't open.
    OpenChecked(Result<(PathBuf, jujuba_model::LineNumber), OpenInEditorError>),

    /// A task of the runtime panicked, with this message, so the work that it did stopped.
    TaskPanicked(String),
}

/// The workspace that the app reviews.
#[derive(Clone, Debug)]
pub struct WorkspaceInfo {
    /// The name of the workspace, such as `default`.
    pub name: String,

    /// The config ID of the repository, which all workspaces of the repository share.
    pub config_id: jujuba_repo::ConfigId,
}

/// A load of a stack that failed, and the range that the jj task still reviews: that of the stack before, or none if no
/// stack loaded yet.
#[derive(Debug)]
pub struct LoadFailure {
    pub error: LoadError,
    pub still_under_review: Option<jujuba_repo::Range>,
}

/// The review that the store holds for the whole repository.
#[derive(Debug)]
pub struct StoredReview {
    pub comments: Vec<jujuba_review::Comment>,

    /// The changes that have marks.
    pub marked: Vec<ChangeId>,

    /// The combined hunk marks of groups of one or more changes.
    pub combined_marks: Vec<jujuba_review::CombinedMarks>,
}

/// The review that the store holds for some changes.
#[derive(Debug)]
pub struct ChangesReview {
    pub changes: Vec<ChangeId>,
    pub marks: jujuba_store::StoredMarks,
}

/// Why the external editor failed.
#[derive(Debug, thiserror::Error)]
pub enum EditorError {
    #[error("Failed to run the editor")]
    Run(#[from] io::Error),

    #[error("The editor failed with {0}")]
    Failed(ExitStatus),
}

/// Why yanked text didn't reach the system's clipboard.
#[derive(Debug, thiserror::Error)]
pub enum YankError {
    /// The system's clipboard failed, so only the terminal's clipboard has the text, which it gets through OSC 52.
    #[error("The system's clipboard failed, so only the terminal's has the text, if the terminal supports OSC 52")]
    TerminalOnly(#[source] Box<dyn std::error::Error + Send + Sync>),

    /// Neither clipboard took the text: writing OSC 52 to the terminal failed with `terminal`, and the system's
    /// clipboard failed too.
    #[error("Failed to put the text on a clipboard: {terminal}")]
    Failed {
        terminal: io::Error,

        #[source]
        system: Box<dyn std::error::Error + Send + Sync>,
    },
}

/// What has the focus border.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focused {
    Pane(Pane),
    Overlay(Overlay),
}

/// A pane of the screen. The panes that show the levels of the review tree stand in the order of the levels, from the
/// outermost on the left, so that the focus moves the way `h` and `l` point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
    /// The commits of the stack.
    Stack,

    /// The list panel, under the stack pane.
    List,

    /// The description of the selected commit, and the files of the selected commits.
    Files,

    /// The diff of the selected entries, or of the whole range while the keys move the commits.
    Diff,
}

/// The state of an open text input, which the mode stack holds.
pub enum OverlayState {
    Editor(Box<CommentEditor>),

    Search(Box<SearchPrompt>),

    Picker(Box<PickerState>),
}

impl OverlayState {
    fn textarea_mut(&mut self) -> &mut TextArea<'static> {
        match self {
            Self::Editor(editor) => &mut editor.textarea,
            Self::Search(prompt) => &mut prompt.query,
            Self::Picker(picker) => picker.query_mut(),
        }
    }

    fn accepts_newlines(&self) -> bool {
        matches!(self, Self::Editor(_))
    }
}

impl jujuba_keymap::TextInput for OverlayState {
    fn kind(&self) -> Input {
        match self {
            Self::Editor(_) => Input::CommentEditor,
            Self::Search(_) => Input::SearchPrompt,
            Self::Picker(picker) => Input::Picker(picker.kind()),
        }
    }
}

/// How the user arranged the panes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewOptions {
    /// How the diff pane arranges the old and new lines.
    pub split: SplitMode,

    /// Whether long text lines wrap onto continuation rows in the diff pane.
    pub wrap: bool,

    /// Which folders the files pane shows as rows, which of them are closed, and whether it shows a tree of
    /// directories rather than a flat list of paths.
    pub folds: jujuba_outline::Folds,

    /// What the diff pane highlights within the changed lines of every file.
    pub diff_mode: DiffMode,
}

/// How the diff pane arranges the old and new lines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, strum::Display)]
#[strum(serialize_all = "lowercase")]
pub enum SplitMode {
    #[default]
    Inline,
    Auto,
    Split,
}

/// Displays an error with its chain of causes, as `error: cause: cause`.
pub struct ErrorChain<'a>(pub &'a dyn std::error::Error);

impl fmt::Display for ErrorChain<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)?;

        let mut source = self.0.source();
        while let Some(error) = source {
            write!(f, ": {error}")?;
            source = error.source();
        }

        Ok(())
    }
}

/// The IDs of the requests to the workers, by which the app tells the result of a request from those of earlier ones.
#[derive(Default)]
pub struct RequestIds(u64);

impl RequestIds {
    /// Returns the ID of a new request.
    pub fn next(&mut self) -> u64 {
        let id = self.0;
        self.0 += 1;

        id
    }
}

/// Whether the store holds the review.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StoreState {
    /// The store is opening, so the review isn't loaded yet.
    Opening,

    Open,

    /// The store failed to open or to load the review, so the review only lives in memory.
    Unavailable,
}

/// The narrowest diff pane, in columns, that shows the hunks side by side, with two sides of a gutter and 40 columns
/// of text each.
pub const MIN_SPLIT_WIDTH: u16 = 100;

/// The scope whose selection's anchor is locked while extending: a pane of the tree, or an open list identified by its
/// opening ID so reopening or nesting a list is a distinct scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExtendScope {
    Stack,
    Files,
    Diff,
    List(u64),
}

/// Whether the workspace is still opening, failed to open, or is open.
enum WorkspaceState {
    Opening,

    /// The workspace failed to open, so the app has nothing to show but the error.
    Unavailable(OpenError),

    /// The workspace is open, and has this name.
    Open {
        workspace: String,
    },
}
