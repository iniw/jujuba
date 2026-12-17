//! Runs jujuba headlessly, so that a test can drive it as a user does and check what it shows.
//!
//! # Testing across the data boundary
//!
//! Behaviour and appearance are tested on opposite sides of the data boundary that separates [`crate::app`] from
//! [`crate::view`].
//!
//! Behaviour tests drive [`TestApp`] with keys, mouse events or repository changes, asserting on the same domain
//! projections that [`crate::view`] renders: [`TestApp::selection_scope`], [`TestApp::focused`], [`TestApp::is_extending`],
//! [`TestApp::version`], [`TestApp::comments`], [`TestApp::search`], [`TestApp::list`], [`TestApp::notice`],
//! [`TestApp::review_progress`], [`TestApp::commit_progress`], [`TestApp::file_progress`],
//! [`TestApp::folder_progress`], [`TestApp::diff_shows_file`] and [`TestApp::state`]. View pane projections
//! (`TestApp::stack_pane`, `TestApp::files_pane` and `TestApp::diff_pane`) are reserved for pane headers, viewport
//! scrolling and tests that specifically check how rows, comments or split diffs project into the visible viewport.
//! Because neither layer carries glyphs or styling, visual changes do not break behaviour tests.
//!
//! Appearance tests sit on the other side of the boundary. Representative layouts live as `insta` snapshots of
//! [`TestApp::screen`] in the `snapshots` submodule. When colour itself is the behaviour (such as syntax highlights,
//! diff mode highlights or change pulses), tests inspect rendered cell styles through [`TestApp::style_of`] or
//! [`TestApp::cells`]. Updating how the UI looks therefore updates snapshots without churning behaviour assertions.
//!
//! # How the harness runs
//!
//! [`TestApp::launch`] starts the real app, with its runtime and workers, on ratatui's [`TestBackend`], on a repository
//! that the test built, for example with `jujuba-repo-fixture`. The test sends keys, and the methods that send them wait until
//! the app is idle: until no work that the app asked for is still running, the app handled every result, and no timer
//! that the app waits for is pending. Like the binary, the harness handles each result with the results that wait
//! behind it, does what they ask of the host through the same worklist, and draws a frame whenever the app's state
//! changed. Work that the app didn't ask for, such as a change that the watcher reports after the test wrote a file,
//! can arrive later, so [`TestApp::wait_until_state`] waits until the app reaches the expected state.
//!
//! The app runs on a virtual clock, which stands still while the app works, so that no test depends on how fast the
//! machine runs. The harness doesn't wait for the app's timers, such as the delay before the app says that a search is
//! still running: once no work is running, it moves the clock ahead to the next timer, as if the time had passed. The app then sees the
//! same times as on a machine that does all its work at once.
//!
//! Each test must run on a Tokio runtime with several threads, such as `#[tokio::test(flavor = "multi_thread")]`,
//! because the app's work runs on spawned tasks and blocking threads.

use std::{
    convert::Infallible,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crate::{
    Clock, EditorError, Event, Options, ReviewRange, Session, Shutdown, SizeLimits, TextEditRequest, YankError,
    app::{
        App, EvolutionPlace, Focused, Notice, PanelList, SearchProgress, SearchTarget, SelectionScope, ShownComment,
        selection::CommitStep,
    },
    view::{
        POSITION_BACKGROUND, SELECTION_BACKGROUND,
        panes::{DiffPane, FilesPane, StackPane},
    },
};
use crossterm::event::{
    Event as TerminalEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use futures::FutureExt as _;
use itertools::Itertools as _;
use jujuba_model::{ChangeId, HunkId, LineNumber, RepoPath, Side};
use jujuba_outline::{EntryKey, Key, Level, Part};
use jujuba_review::Progress;
use ratatui::{Terminal, backend::TestBackend, layout::Position, style::Style};
use tempfile::TempDir;

mod comment_anchors;
mod comment_deletion;
mod comments;
mod content;
mod editor;
mod frames;
mod lists;
mod marks;
mod menus;
mod movement;
mod pickers;
mod ranges;
mod reloads;
mod restarts;
mod rewrites;
mod search;
mod side_by_side;
mod snapshots;
mod statusline;
mod support;
mod versions;
mod wrapping;

/// The app on a test backend.
pub struct TestApp {
    session: Session<TestBackend>,
    shutdown: Shutdown,
    host: Host,

    /// The state directory that [`TestApp::launch`] created, which holds the database until the test app is dropped.
    _state_dir: Option<TempDir>,

    /// The directory that stands in for jj's directory of the repositories' configs, where the app creates the config
    /// ID of the repository, so that the tests don't write to the user's config directory.
    _repo_configs_dir: TempDir,

    /// Whether the app asked to quit.
    quit: bool,
}

impl TestApp {
    /// Starts the app on the workspace at `path` with a new state directory, and waits until it is idle.
    pub async fn launch(path: &Path) -> Self {
        let state_dir = TempDir::new().expect("the temporary directory can be created");
        let mut harness = Self::launch_with(Self::options(path, state_dir.path())).await;
        harness._state_dir = Some(state_dir);

        harness
    }

    /// Starts the app on the workspace at `path` with the state directory `state_dir`, for example to restart it on the
    /// review of an earlier run, and waits until it is idle.
    pub async fn launch_in(path: &Path, state_dir: &Path) -> Self {
        Self::launch_with(Self::options(path, state_dir)).await
    }

    /// Starts the app with `options`, and waits until it is idle.
    pub async fn launch_with(options: Options) -> Self {
        let mut harness = Self::start(options);
        harness.settle().await;

        harness
    }

    /// The options of [`launch`](Self::launch): the workspace at `path`, reviewing the default range,
    /// `trunk()..heads(@::)`, with jj's configuration from the environment but without the user's config files, the
    /// default size limits, 256 colours, the database under `state_dir`, and a virtual clock.
    pub fn options(path: &Path, state_dir: &Path) -> Options {
        Options {
            path: path.to_owned(),
            review_range: ReviewRange::Range { base: None, head: None },
            jj_config: jujuba_repo::Config::from_environment().with_user_config([]),
            limits: SizeLimits::default(),
            truecolor: false,
            state_dir: state_dir.to_owned(),
            clock: Clock::Virtual,
        }
    }

    /// Makes `clipboard` stand in for the clipboards: it gets the yanked text, and returns whether the system's
    /// clipboard took it.
    pub fn set_clipboard(&mut self, clipboard: impl FnMut(&str) -> Result<(), YankError> + Send + 'static) {
        self.host.clipboard = Box::new(clipboard);
    }

    /// Presses each group of keys in `keys`, waiting until the app is idle after each group.
    ///
    /// Keys within one group are sent back-to-back without waiting, so a test can still exercise type-ahead by putting
    /// them in one string (such as `"%l%l"`). Each group may mix plain characters and `<...>` key tokens such as
    /// `<esc>`, `<enter>` or `<c-r>`.
    pub async fn keys<I, S>(&mut self, keys: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        for group in keys {
            self.keys_ahead(group.as_ref());
            self.settle().await;
        }
    }

    /// Presses `keys` without waiting until the app is idle, as when the user types ahead.
    ///
    /// Uses the same Neovim-style key syntax as [`keys`](Self::keys).
    pub fn keys_ahead(&mut self, keys: &str) {
        for (code, modifiers) in parse_keys(keys) {
            self.send_key(code, modifiers);
        }
    }

    /// Clicks the first place on the screen that shows `text`, and waits until the app is idle.
    ///
    /// # Panics
    ///
    /// If the screen doesn't show `text`.
    pub async fn click_on(&mut self, text: &str) {
        let position = self.expect_position_of(text);
        self.mouse(MouseEventKind::Down(MouseButton::Left), position);
        self.mouse(MouseEventKind::Up(MouseButton::Left), position);
        self.settle().await;
    }

    /// Turns the mouse wheel one step down, or up unless `down`, with the pointer at `position`, and waits until the
    /// app is idle.
    pub async fn wheel(&mut self, position: Position, down: bool) {
        let kind = if down {
            MouseEventKind::ScrollDown
        } else {
            MouseEventKind::ScrollUp
        };
        self.mouse(kind, position);
        self.settle().await;
    }

    /// Resizes the screen to `width` columns and `height` rows, as a terminal does without telling the app first, and
    /// draws a frame.
    pub fn resize(&mut self, width: u16, height: u16) {
        self.session.terminal_mut().backend_mut().resize(width, height);
        self.draw();
    }

    /// Handles `event` and what it asks the host to do, as the binary does, then draws a frame if the state changed.
    pub fn handle(&mut self, event: Event) {
        let Ok(flow) = self
            .session
            .handle_with(event, &mut self.host)
            .now_or_never()
            .expect("the harness's host does its work at once");
        self.quit |= flow.is_break();

        if self.session.needs_redraw() {
            self.draw();
        }
    }

    /// Handles the events that arrive until `done` accepts the app's state, as the last frame showed it.
    ///
    /// # Panics
    ///
    /// If `done` doesn't accept the state within the timeout.
    pub async fn wait_until_state(&mut self, mut done: impl FnMut(&Self) -> bool) {
        let deadline = Instant::now() + TIMEOUT;

        loop {
            self.draw();
            if done(self) {
                return;
            }

            let Some(event) = self.next_event(deadline).await else {
                panic!("the app's state didn't change as expected in time:\n{}", self.screen());
            };
            self.handle_queued(event);
        }
    }

    /// Handles the events that arrive until `done` accepts the screen, calls `check` after each of them and the events
    /// that waited behind it, to check every frame that the app draws on its way, and then handles events as
    /// [`settle_checking`](Self::settle_checking) does.
    ///
    /// # Panics
    ///
    /// If `done` doesn't accept the screen within the timeout.
    pub async fn wait_until_checking(
        &mut self,
        mut done: impl FnMut(&Screen) -> bool,
        mut check: impl FnMut(&mut Self),
    ) -> Screen {
        let deadline = Instant::now() + TIMEOUT;

        loop {
            let screen = self.screen();
            if done(&screen) {
                break;
            }

            let Some(event) = self.next_event(deadline).await else {
                panic!("the screen didn't change as expected in time:\n{screen}");
            };
            self.handle_queued(event);
            check(self);
        }

        self.settle_checking(check).await;

        self.screen()
    }

    /// Handles the events that arrive until one that `matches` accepts, which it handles too, and then handles events
    /// until the app is idle, as [`settle`](Self::settle) does.
    ///
    /// # Panics
    ///
    /// If no such event arrives within the timeout.
    pub async fn wait_for_event(&mut self, mut matches: impl FnMut(&Event) -> bool) {
        let deadline = Instant::now() + TIMEOUT;

        loop {
            let Some(event) = self.next_event(deadline).await else {
                panic!("the event didn't arrive in time:\n{}", self.screen());
            };
            let found = matches(&event);
            self.handle(event);
            if found {
                break;
            }
        }

        self.settle().await;
    }

    /// Handles events until no work is running, no result waits to be handled, and no timer that the app waits for is
    /// pending.
    ///
    /// # Panics
    ///
    /// If the app is still busy after the timeout.
    pub async fn settle(&mut self) {
        self.settle_checking(|_| {}).await;
    }

    /// Handles events as [`settle`](Self::settle) does, and calls `check` after each of them and the events that waited
    /// behind it, to check every frame that the app draws on its way, such as those between a reload and the work that
    /// it asks for.
    ///
    /// # Panics
    ///
    /// If the app is still busy after the timeout.
    pub async fn settle_checking(&mut self, mut check: impl FnMut(&mut Self)) {
        let deadline = Instant::now() + TIMEOUT;

        loop {
            let event = if !self.session.is_idle() {
                let remaining = deadline.saturating_duration_since(Instant::now());

                match tokio::time::timeout(remaining, self.session.next_event_or_idle()).await {
                    Ok(Some(event)) => event,
                    Ok(None) => continue,
                    Err(_) => panic!("the app is still busy after {TIMEOUT:?}"),
                }
            } else if self.session.awaits_timer() {
                assert!(
                    Instant::now() < deadline,
                    "the app still waits for timers after {TIMEOUT:?}"
                );

                self.session.skip_to_next_timer().expect("the app waits for a timer")
            } else {
                break;
            };
            self.handle_queued(event);
            check(self);
        }
    }

    /// Waits for the next result of the app's work, and returns it without handling it, for example to time how long
    /// the app takes to handle it.
    ///
    /// # Panics
    ///
    /// If no result arrives within the timeout.
    pub async fn next_result(&mut self) -> Event {
        tokio::time::timeout(TIMEOUT, self.session.next_event())
            .await
            .expect("a result arrives in time")
    }

    /// The app's state, as the last frame showed it. Every event that the test app handles draws a frame if the state
    /// changed.
    ///
    /// Behaviour tests assert on this state directly or through the domain accessors below (see the [module docs](self))
    /// rather than on rendered [`Screen`] text or pane projections.
    pub fn state(&self) -> &App {
        &self.session.app
    }

    /// What currently has the focus border.
    pub fn focused(&self) -> Focused {
        self.state().focused()
    }

    /// Whether movements currently extend the selection of the focused pane or list.
    pub fn is_extending(&self) -> bool {
        self.state().is_extending()
    }

    /// The evolution version currently shown instead of the selected commit, if any.
    pub fn version(&self) -> Option<EvolutionPlace> {
        self.state().shown_evolution_place()
    }

    /// The path from the commit down to the head of the selection.
    pub fn head_path(&self) -> SelectionPath {
        let state = self.state();

        path_to(state, state.head_part())
    }

    /// The nested chain of active scopes from the selected commits down to the focused level.
    pub fn selection_scope(&self) -> SelectionScope {
        self.state().selection_scope()
    }

    /// The path from the commit down to the anchor of the selection.
    pub fn anchor_path(&self) -> SelectionPath {
        let state = self.state();
        let tree = &state.document().tree;
        let anchor = match state.selection().nodes().filter(|nodes| nodes.is_in(tree)) {
            Some(nodes) => nodes.anchor_part(tree),
            None => state.head_part(),
        };

        path_to(state, anchor)
    }

    /// The path from the commit down to the position kept in view across panes.
    pub fn position_path(&self) -> SelectionPath {
        let state = self.state();

        path_to(state, state.position())
    }

    /// Semantic snapshot of focus, extend state, level, commit range, version, and selection paths for reversibility
    /// assertions.
    pub fn selection_state(&self) -> SelectionState {
        let state = self.state();

        SelectionState {
            focused: state.focused(),
            is_extending: state.is_extending(),
            level: state.head_part().level(),
            commits: state.selection().commits().map(|commits| {
                let (anchor, head) = commits.ends();
                (anchor.clone(), head.clone())
            }),
            version: state.shown_evolution_place(),
            anchor: self.anchor_path(),
            head: self.head_path(),
            position: self.position_path(),
        }
    }

    /// The active notice, if any.
    pub fn notice(&self) -> Option<&Notice> {
        self.state().notice()
    }

    /// The overall review progress across the stack.
    pub fn review_progress(&self) -> Progress {
        self.state().progress().stack()
    }

    /// The pane projection of the stack pane, for header and visible-viewport checks (see the [module docs](self)).
    pub fn stack_pane(&self) -> StackPane<'_> {
        StackPane::new(self.state())
    }

    /// The pane projection of the files pane, for header and visible-viewport checks (see the [module docs](self)).
    pub fn files_pane(&self) -> FilesPane<'_> {
        FilesPane::new(self.state())
    }

    /// The pane projection of the diff pane, for header and visible-viewport checks (see the [module docs](self)).
    pub fn diff_pane(&self) -> DiffPane<'_> {
        DiffPane::new(self.state())
    }

    /// The list currently represented by the list panel.
    pub fn list(&self) -> PanelList<'_> {
        self.state().panel_list()
    }

    /// Every comment currently placed in the review, in review order.
    pub fn comments(&self) -> impl Iterator<Item = ShownComment<'_>> {
        self.state().comments().in_order()
    }

    /// Where the first inline comment with `body` attaches in the currently shown commit of the shown document, if
    /// placed there.
    pub fn shown_comment_under(&self, body: &str) -> Option<crate::app::Under> {
        let state = self.state();
        let (shown_commit, _) = state.shown_commit()?;
        let shown_index = shown_commit.index_in_parent();
        let placed = state.document().placements.commit(shown_index)?;

        placed.comments().iter().find_map(|placed| {
            let comment = state.comments().get(placed.id.comment)?;
            (comment.body.as_ref() == body).then_some(placed.under)
        })
    }

    /// The hunk index and line text under which the inline comment with `body` attaches in the currently shown commit.
    pub fn shown_comment_line(&self, body: &str) -> Option<(usize, &str)> {
        let crate::app::Under::Line { entry, hunk, line } = self.shown_comment_under(body)? else {
            return None;
        };
        let model = self.shown_commit()?;
        let text = match model.entry(entry)? {
            crate::commits::Entry::Description(description) => match &description.lines {
                crate::commits::DescriptionLines::Text { ranges, .. } => {
                    let range = ranges.get(line as usize)?;
                    &description.text[range.start as usize..range.end as usize]
                }
                crate::commits::DescriptionLines::Diff(diff) => diff.hunk().row(line as usize)?.text,
                crate::commits::DescriptionLines::Unchanged => return None,
            },
            crate::commits::Entry::File(file) => {
                file.full
                    .as_ref()?
                    .text
                    .as_ref()?
                    .diff
                    .hunk(hunk)?
                    .row(line as usize)?
                    .text
            }
        };

        Some((hunk, text))
    }

    /// Whether the files pane currently attaches a comment with `body` to any file or folder in the shown commit.
    pub fn files_pane_has_comment(&self, body: &str) -> bool {
        let state = self.state();
        let Some(lines) = crate::app::FilesPaneLines::new(state) else {
            return false;
        };

        (0..lines.count()).any(|index| match lines.line(index) {
            crate::app::FilesLineRef::Comment { id, .. } => state
                .comments()
                .get(id.comment)
                .is_some_and(|comment| comment.body.as_ref() == body),
            _ => false,
        })
    }

    /// The title of the stack commit under which the stack pane attaches a comment with `body`, if any.
    pub fn stack_pane_comment_commit(&self, body: &str) -> Option<&str> {
        let state = self.state();
        let lines = state.stack_pane_lines();

        lines.lines.iter().find_map(|line| match *line {
            crate::app::StackLineRef::Comment { commit, id } => state
                .comments()
                .get(id)
                .filter(|comment| comment.body.as_ref() == body)
                .and_then(|_| state.commits().get(commit))
                .map(|model| model.title()),
            crate::app::StackLineRef::Commit(_) => None,
        })
    }

    /// The comment that the next `cd` deletes, if any.
    pub fn next_deleted_comment(&self) -> Option<ShownComment<'_>> {
        let id = self.state().next_deleted()?;

        self.state().comments().shown(id)
    }

    /// The progress of the active or most recent search, if any.
    pub fn search(&self) -> Option<SearchProgress<'_>> {
        self.state().search_progress()
    }

    /// The resolved targets of the last search's matches, in order.
    pub fn search_targets(&self) -> impl Iterator<Item = SearchTarget<'_>> {
        let state = self.state();
        let matches = state.search_progress().map_or(&[][..], |progress| progress.matches);

        matches
            .iter()
            .filter_map(move |found| SearchTarget::resolve(state, found))
    }

    pub fn comment_editor(&self) -> Option<&crate::app::CommentEditor> {
        match self.state().modes().input() {
            Some(crate::app::OverlayState::Editor(editor)) => Some(editor),
            _ => None,
        }
    }

    pub fn picker(&self) -> Option<&crate::app::PickerState> {
        match self.state().modes().input() {
            Some(crate::app::OverlayState::Picker(picker)) => Some(picker),
            _ => None,
        }
    }

    /// The matches found by the open search prompt's preview, if a preview search is active.
    pub fn preview_matches(&self) -> Option<&[crate::app::SearchMatch]> {
        let state = self.state();

        match state.search_prompt()?.status(state.now().instant) {
            crate::app::PreviewStatus::Search { progress, .. } => Some(progress.matches),
            crate::app::PreviewStatus::Idle | crate::app::PreviewStatus::Invalid(_) => None,
        }
    }

    pub fn menu_rows(&self, menu: jujuba_keymap::Menu) -> Vec<jujuba_keymap::MenuRow> {
        let state = self.state();

        state
            .modes()
            .menu_sections(menu, state.is_extending(), |action| state.applies(action))
            .into_iter()
            .flat_map(|section| section.rows)
            .collect()
    }

    /// Handles the events that arrive, but holds back those that `hold` accepts, until an event arrives that `last`
    /// accepts, and returns the held events, oldest first.
    pub async fn hold_events(
        &mut self,
        mut hold: impl FnMut(&Event) -> bool,
        mut last: impl FnMut(&Event) -> bool,
    ) -> Vec<Event> {
        let mut held = Vec::new();
        loop {
            let event = self.next_result().await;
            let is_last = last(&event);

            if hold(&event) {
                held.push(event);
            } else {
                self.handle(event);
            }

            if is_last {
                return held;
            }
        }
    }

    /// Handles the events that arrive until a new stack arrives, holding back the diffs that the workers prepare.
    pub async fn reload_holding_diffs(&mut self) -> Vec<Event> {
        self.hold_events(
            |event| matches!(event, Event::Diffed(_)),
            |event| matches!(event, Event::StackLoaded(_)),
        )
        .await
    }

    /// Starts the app with `options`, delivering the stacks before the review if `stack_first` or after it otherwise.
    pub async fn launch_in_order(options: Options, stack_first: bool) -> Self {
        let mut app = Self::start(options);
        let (mut review, mut stack) = (false, false);
        let mut events = app
            .hold_events(
                |event| matches!(event, Event::ReviewLoaded(_) | Event::StackLoaded(_)),
                |event| {
                    review |= matches!(event, Event::ReviewLoaded(_));
                    stack |= matches!(event, Event::StackLoaded(_));

                    review && stack
                },
            )
            .await;
        // The sort is stable, so the stacks keep their order.
        events.sort_by_key(|event| matches!(event, Event::ReviewLoaded(_)) == stack_first);

        for event in events {
            app.handle(event);
        }

        app.settle().await;

        app
    }

    /// The comments that the store holds for the app with the state directory `state_dir`.
    pub async fn saved_comments(state_dir: &Path) -> Vec<jujuba_review::Comment> {
        let store = jujuba_store::Store::open(&Self::saved_database(state_dir), 1000)
            .await
            .expect("the store opens");
        let comments = store.comments().await.expect("the store reads");
        store.close().await;

        comments
    }

    /// The path of the database of the one repository that the app with the state directory `state_dir` reviewed.
    pub fn saved_database(state_dir: &Path) -> PathBuf {
        let repos = std::fs::read_dir(state_dir.join("jujuba").join("repos")).expect("the app made the store");
        let Ok(repo) = repos.exactly_one() else {
            panic!("the app reviews one repository");
        };

        repo.expect("the directory can be read").path().join("review.db")
    }

    /// The progress of the commit with `title` in the stack.
    pub fn commit_progress(&self, title: &str) -> Option<Progress> {
        let state = self.state();

        state.commits().iter().enumerate().find_map(|(index, commit)| {
            (commit.title() == title)
                .then(|| state.progress().commit(index).map(|progress| progress.total))
                .flatten()
        })
    }

    /// The progress of the file at `path` in the shown commit.
    pub fn file_progress(&self, path: &str) -> Option<Progress> {
        let state = self.state();
        let (commit, model) = state.shown_commit()?;
        let progress = state.document_progress(commit.index_in_parent())?;
        let file = model.files().iter().position(|file| file.path.as_ref() == path)?;

        Some(progress.files[file])
    }

    /// The progress of the folder at `path` in the shown commit.
    pub fn folder_progress(&self, path: &str) -> Option<Progress> {
        let state = self.state();
        let (commit, _) = state.shown_commit()?;
        let progress = state.document_progress(commit.index_in_parent())?;
        let folder = commit.folders().find(|folder| folder.key().as_ref() == path)?;
        let first = folder.first().index_in_parent();

        Some(progress.entries(first..first + folder.entries().len()))
    }

    /// Whether the diff pane's shown entries include the file at `path`.
    pub fn diff_shows_file(&self, path: &str) -> bool {
        self.diff_shows_entry(|model| {
            let file = model.files().iter().position(|file| file.path.as_ref() == path)?;

            Some(model.file_entry(file))
        })
    }

    /// Whether the diff pane's shown entries include the commit's description.
    pub fn diff_shows_description(&self) -> bool {
        self.diff_shows_entry(|model| model.description().map(|_| 0))
    }

    /// The commit whose entries are listed: the position's commit, combined range, or evolution version.
    pub fn shown_commit(&self) -> Option<&crate::commits::CommitModel> {
        self.state().shown_commit().map(|(_, model)| model)
    }

    /// The file at `path` in [`shown_commit`](Self::shown_commit), if present.
    pub fn shown_file(&self, path: &str) -> Option<&crate::commits::FileModel> {
        self.shown_commit()?
            .files()
            .iter()
            .find(|file| file.path.as_ref() == path)
    }

    /// The text of the currently selected diff line, if the selection head is on a loaded diff line.
    pub fn selected_line_text(&self) -> Option<&str> {
        let state = self.state();
        let line = state.head_node();
        if line.level() != jujuba_outline::Level::Line {
            return None;
        }
        let hunk = line.parent()?;
        let (_, file) = state.document().file_of(hunk.parent()?)?;

        Some(
            file.full
                .as_ref()?
                .text
                .as_ref()?
                .diff
                .hunk(hunk.index_in_parent())?
                .row(line.index_in_parent())?
                .text,
        )
    }

    /// All loaded diff rows of the entries currently shown by the diff pane (both file diffs and description
    /// interdiffs), in document order.
    pub fn diff_rows(&self) -> Vec<jujuba_diff::Row<'_>> {
        let state = self.state();
        let document = state.document();
        match state.document_loading() {
            Some(crate::app::Loading::Failed(_)) => return Vec::new(),
            Some(crate::app::Loading::Listing { .. }) if !document.has_entries() => return Vec::new(),
            _ => {}
        }

        let selected = state.selected_entries();
        let mut rows = Vec::new();
        let commits = match state.head_node().ancestor(jujuba_outline::Level::Commit) {
            Some(commit) => itertools::Either::Left(std::iter::once(commit)),
            None => itertools::Either::Right(document.tree.root().children()),
        };
        for commit in commits {
            let Some(model) = document.commits.get(commit.index_in_parent()) else {
                continue;
            };
            for entry in commit.children() {
                if selected.is_some_and(|entries| !entries.covers(entry)) {
                    continue;
                }
                match model.entry(entry.index_in_parent()) {
                    Some(crate::commits::Entry::Description(description)) => {
                        if let crate::commits::DescriptionLines::Diff(diff) = &description.lines {
                            rows.extend(diff.hunk().rows());
                        }
                    }
                    Some(crate::commits::Entry::File(file)) => {
                        if let Some(text) = file.full.as_ref().and_then(|full| full.text.as_ref()) {
                            for hunk in text.diff.hunks() {
                                rows.extend(hunk.rows());
                            }
                        }
                    }
                    None => {}
                }
            }
        }

        rows
    }

    /// Closes this session and starts a new one in the workspace at `root`, with the state directory `state_dir` where
    /// the closed app saved its review.
    pub async fn restart(self, root: &Path, state_dir: &Path) -> Self {
        self.close().await;

        Self::launch_in(root, state_dir).await
    }

    /// Draws a frame.
    pub fn draw(&mut self) {
        self.session.draw().expect("the test backend never fails");
    }

    /// Draws a frame and returns the rendered [`Screen`].
    ///
    /// Intended for appearance snapshots (as in the `snapshots` submodule); behaviour assertions belong on domain
    /// accessors such as [`selection_scope`](Self::selection_scope), [`head_path`](Self::head_path) and [`state`](Self::state) (see the [module docs](self)).
    pub fn screen(&mut self) -> Screen {
        self.draw();

        let buffer = self.session.terminal().backend().buffer();
        let width = usize::from(buffer.area.width);
        let mut text = String::new();
        for row in buffer.content.chunks(width) {
            let selected = row
                .iter()
                .any(|cell| [SELECTION_BACKGROUND, POSITION_BACKGROUND].contains(&cell.bg));
            text.push(if selected { '▌' } else { ' ' });
            let start = text.len();

            for cell in row {
                text.push_str(cell.symbol());
            }

            text.truncate(start + text[start..].trim_end().len());
            text.push('\n');
        }

        Screen(text)
    }

    /// Draws a frame and returns the trimmed text of the statusline row.
    pub fn statusline(&mut self) -> String {
        self.screen().0.lines().last().unwrap_or_default().trim().to_owned()
    }

    /// Draws a frame and returns the symbol and the style of each cell of the screen, by row.
    ///
    /// Use this or [`style_of`](Self::style_of) when colour or text style itself is the behaviour under test; see the
    /// [module docs](self).
    pub fn cells(&mut self) -> Vec<Vec<(String, Style)>> {
        self.draw();

        let buffer = self.session.terminal().backend().buffer();

        buffer
            .content
            .chunks(usize::from(buffer.area.width))
            .map(|row| {
                row.iter()
                    .map(|cell| (cell.symbol().to_owned(), cell.style()))
                    .collect()
            })
            .collect()
    }

    /// Draws a frame and returns the style of the first cell of the first place on the screen that shows `text`, if
    /// one does.
    ///
    /// Use this or [`cells`](Self::cells) when colour or styling itself is the behaviour under test; for everything
    /// else, prefer the data-model accessors described in the [module docs](self).
    pub fn style_of(&mut self, text: &str) -> Option<Style> {
        let position = self.position_of(text)?;

        Some(self.session.terminal().backend().buffer()[position].style())
    }

    /// Draws a frame and returns the position of the first cell of the first place on the screen that shows `text`,
    /// scanning the rows from the top, if one does.
    pub fn position_of(&mut self, text: &str) -> Option<Position> {
        self.draw();

        let buffer = self.session.terminal().backend().buffer();
        let width = usize::from(buffer.area.width);
        // The text of a row, and the byte where the symbol of each of its cells starts in the text.
        let (mut line, mut starts) = (String::new(), Vec::with_capacity(width));

        for (y, row) in (0..).zip(buffer.content.chunks(width)) {
            line.clear();
            starts.clear();

            for cell in row {
                starts.push(line.len());
                line.push_str(cell.symbol());
            }

            if let Some(byte) = line.find(text) {
                let x = starts.partition_point(|&start| start <= byte) - 1;
                return Some(Position::new(u16::try_from(x).ok()?, y));
            }
        }

        None
    }

    /// The texts that the app yanked, oldest first.
    pub fn yanked(&self) -> &[String] {
        &self.host.yanked
    }

    /// The files that the app opened in the editor, with the line, oldest first.
    pub fn opened(&self) -> &[(PathBuf, u32)] {
        &self.host.opened
    }

    /// How many times the app asked to stop the process.
    pub fn suspensions(&self) -> usize {
        self.host.suspensions
    }

    /// Whether the app asked to quit.
    pub fn has_quit(&self) -> bool {
        self.quit
    }

    /// Ends the app as quitting does, and waits until the store saved the review.
    pub async fn close(self) {
        drop(self.session);
        self.shutdown.wait().await;
    }

    /// Starts the app with `options`, without handling any of its events, so that a test can choose their order. The
    /// configs of the repositories are in a new temporary directory, whatever `options` says.
    fn start(mut options: Options) -> Self {
        let repo_configs_dir = TempDir::new().expect("the temporary directory can be created");
        options.jj_config = options
            .jj_config
            .with_repo_configs_dir(repo_configs_dir.path().to_owned());
        let terminal = Terminal::new(TestBackend::new(SIZE.0, SIZE.1)).expect("the test backend never fails");
        let (session, shutdown) = Session::start(options, terminal);

        Self {
            session,
            shutdown,
            host: Host {
                yanked: Vec::new(),
                clipboard: Box::new(|_| Ok(())),
                opened: Vec::new(),
                suspensions: 0,
            },
            _state_dir: None,
            _repo_configs_dir: repo_configs_dir,
            quit: false,
        }
    }

    /// Handles `event`, which the app's runtime sent, and the events that wait behind it, and what they ask the host to
    /// do, as the binary does, then draws a frame if the state changed.
    fn handle_queued(&mut self, event: Event) {
        let Ok(flow) = self
            .session
            .handle_with_queued(event, &mut self.host)
            .now_or_never()
            .expect("the harness's host does its work at once");
        self.quit |= flow.is_break();

        if self.session.needs_redraw() {
            self.draw();
        }
    }

    fn send_key(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        self.handle(Event::Terminal(TerminalEvent::Key(KeyEvent::new(code, modifiers))));
    }

    fn mouse(&mut self, kind: MouseEventKind, position: Position) {
        self.handle(Event::Terminal(TerminalEvent::Mouse(MouseEvent {
            kind,
            column: position.x,
            row: position.y,
            modifiers: KeyModifiers::NONE,
        })));
    }

    fn expect_position_of(&mut self, text: &str) -> Position {
        self.position_of(text)
            .unwrap_or_else(|| panic!("the screen doesn't show {text:?}:\n{}", self.screen()))
    }

    /// Whether the diff pane's body currently includes the entry returned by `entry_index` for the head commit.
    fn diff_shows_entry(&self, entry_index: impl FnOnce(&crate::commits::CommitModel) -> Option<usize>) -> bool {
        let state = self.state();
        let document = state.document();
        match state.document_loading() {
            Some(crate::app::Loading::Failed(_)) => return false,
            Some(crate::app::Loading::Listing { .. }) if !document.has_entries() => return false,
            _ => {}
        }
        let Some(commit) = state.head_node().ancestor(jujuba_outline::Level::Commit) else {
            return false;
        };
        let Some(model) = document.commits.get(commit.index_in_parent()) else {
            return false;
        };
        let Some(entry) = entry_index(model).and_then(|index| commit.child(index)) else {
            return false;
        };

        state.selected_entries().is_none_or(|entries| entries.covers(entry))
    }

    /// Returns the next event that arrives before `deadline`: the event of the app's next timer, whose time the
    /// harness skips, while no work is running, or else the next result of the app's work or notification of the
    /// watcher.
    async fn next_event(&mut self, deadline: Instant) -> Option<Event> {
        if self.session.is_idle()
            && let Some(event) = self.session.skip_to_next_timer()
        {
            return Some(event);
        }

        let remaining = deadline.saturating_duration_since(Instant::now());

        tokio::time::timeout(remaining, self.session.next_event()).await.ok()
    }
}

/// What stands in for the binary's host. The editor leaves the input's text as it is, and a stopped process continues
/// at once, as after `fg`.
struct Host {
    /// The texts that the app yanked, oldest first.
    yanked: Vec<String>,

    /// What stands in for the clipboards: it gets the yanked text and returns whether the system's clipboard took it.
    clipboard: Box<Clipboard>,

    /// The files that the app opened in the editor, with the line, oldest first.
    opened: Vec<(PathBuf, u32)>,

    /// How many times the app asked to stop the process.
    suspensions: usize,
}

impl crate::Host<TestBackend> for Host {
    type Error = Infallible;

    fn yank(&mut self, text: String) -> Option<Result<(), YankError>> {
        let result = (self.clipboard)(&text);
        self.yanked.push(text);

        Some(result)
    }

    async fn edit(
        &mut self,
        _: &mut Session<TestBackend>,
        edit: TextEditRequest,
    ) -> Result<Result<String, EditorError>, Infallible> {
        Ok(Ok(edit.text))
    }

    async fn open(
        &mut self,
        _: &mut Session<TestBackend>,
        path: PathBuf,
        line: u32,
    ) -> Result<Result<(), EditorError>, Infallible> {
        self.opened.push((path, line));

        Ok(Ok(()))
    }

    async fn suspend(&mut self, _: &mut Session<TestBackend>) -> Result<(), Infallible> {
        self.suspensions += 1;

        Ok(())
    }
}

/// The path from a commit of the document down to a node or a folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SelectionPath {
    /// The commit, or the newest commit of a range of several commits, whose combined diff the panes show.
    pub commit: Option<CommitStep>,

    /// The steps inside the commit down to the target node or folder.
    pub steps: Vec<PathStep>,
}

/// A step inside a commit along a [`SelectionPath`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathStep {
    Description,
    File(RepoPath),

    /// The folder of the directory at this path.
    Folder(RepoPath),

    /// The hunk at `index` of the `count` hunks of its entry.
    Hunk {
        index: usize,
        count: usize,
    },

    /// The line numbered `number` on `side` of a file's diff, or among the lines of a description.
    Line {
        side: Side,
        number: LineNumber,
    },

    /// The token at this index of its line.
    Token(usize),
}

/// The path from the commit down to `part`. A folder comes after its commit, in place of its entries.
fn path_to(app: &App, part: Part<'_, HunkId>) -> SelectionPath {
    let (end, folder) = match part {
        Part::Node(node) => (node, None),
        Part::Folder(folder) => (folder.first().parent().unwrap_or(folder.first()), Some(folder)),
    };
    let mut commit = None;
    let mut steps = Vec::new();

    for node in end.path() {
        match node.key() {
            Key::Root => {}
            Key::Commit(id) => {
                commit = Some(CommitStep {
                    id: id.clone(),
                    prefix_len: app
                        .commit_model(id)
                        .map_or(0, |commit| commit.details.change_id_prefix_len),
                });
            }
            Key::Entry(EntryKey::Description(_)) => steps.push(PathStep::Description),
            Key::Entry(EntryKey::File(path)) => steps.push(PathStep::File(path.clone())),
            Key::Hunk(_) => steps.push(PathStep::Hunk {
                index: node.index_in_parent(),
                count: node.parent().map_or(0, |entry| entry.children().len()),
            }),
            Key::Line(line) => steps.push(PathStep::Line {
                side: line.side,
                number: line.number,
            }),
            Key::Token(index) => steps.push(PathStep::Token(index)),
        }
    }

    if let Some(folder) = folder {
        steps.push(PathStep::Folder(folder.key().clone()));
    }

    SelectionPath { commit, steps }
}

/// Semantic snapshot of focus, extend state, level, commit range, evolution version, and selection paths.
#[derive(Debug, PartialEq, Eq)]
pub struct SelectionState {
    pub focused: Focused,
    pub is_extending: bool,
    pub level: Level,
    pub commits: Option<(ChangeId, ChangeId)>,
    pub version: Option<EvolutionPlace>,
    pub anchor: SelectionPath,
    pub head: SelectionPath,
    pub position: SelectionPath,
}

/// The text of the screen, one line per row, without trailing spaces. Each row starts with `▌` when it shows a selected
/// node or item, which includes a row that holds the position, and with a space otherwise.
#[derive(Clone, Debug, PartialEq, Eq, derive_more::Display)]
pub struct Screen(String);

impl Screen {
    pub fn contains(&self, text: &str) -> bool {
        self.0.contains(text)
    }

    /// The row of the screen that contains `text`, if any.
    pub fn line_with(&self, text: &str) -> Option<&str> {
        self.0.lines().find(|line| line.contains(text))
    }

    /// The rows of the screen that show a selected node or item, without their marks.
    pub fn selected_lines(&self) -> impl Iterator<Item = &str> {
        self.0.lines().filter_map(|line| line.strip_prefix('▌'))
    }

    /// The pane or the panel whose header starts with the words `name`, such as `Diff`, `Unreviewed` or
    /// `Search · fuzzy`, the first one from the top left, or a pane without a header and rows if the screen shows none.
    pub fn pane(&self, name: &str) -> Pane {
        let lines = self.0.lines().map(|line| line.chars().collect_vec()).collect_vec();
        let corner = format!("┌ {name}").chars().collect_vec();
        let Some((top, left)) = lines.iter().enumerate().find_map(|(top, line)| {
            let left = (0..line.len()).find(|&left| {
                // A name ends where its word ends, so that `Comment` isn't `Comments`.
                line[left..].starts_with(&corner)
                    && line.get(left + corner.len()).is_none_or(|next| !next.is_alphanumeric())
            })?;

            Some((top, left))
        }) else {
            return Pane::default();
        };
        let border = &lines[top];
        let right = (left..border.len())
            .find(|&right| border[right] == '┐')
            .unwrap_or(border.len());
        let border: String = border[left + 2..right].iter().collect();
        // The fields end where the border goes on, to the hints or to the corner.
        let (header, hints) = border.split_once(" ─").unwrap_or((&border, ""));
        let mut rows = lines[top + 1..]
            .iter()
            .take_while(|line| line.get(left) != Some(&'└'))
            .map(|line| {
                let row: String = line
                    .get(left + 1..right.min(line.len()))
                    .unwrap_or_default()
                    .iter()
                    .collect();

                row.trim_end().to_owned()
            })
            .collect_vec();
        while rows.last().is_some_and(String::is_empty) {
            rows.pop();
        }

        Pane {
            header: header.split_whitespace().join(" "),
            hints: hints.trim_start_matches(['─', ' ']).trim_end().to_owned(),
            rows,
        }
    }
}

/// A pane or a panel on the screen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pane {
    /// The text of the top border from the name to the last field, with one space for each run of spaces, because the
    /// fields' padding says nothing of what the pane shows, such as `Diff · 0/1 · + 1 − 0 · src/lib.rs`.
    pub header: String,

    /// The hints at the end of the top border, such as `enter Save · esc Close`, or nothing.
    pub hints: String,

    /// The lines between the borders, from the top to the last one that shows something, without trailing spaces.
    pub rows: Vec<String>,
}

/// The size of the screen, in columns and rows.
pub const SIZE: (u16, u16) = (120, 30);

/// Splits a Neovim-style key sequence into individual key tokens (plain characters or `<...>` tokens).
pub fn split_keys(mut keys: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        let character = keys.chars().next()?;
        let len = if character == '<' {
            keys.find('>')
                .unwrap_or_else(|| panic!("unterminated key token in {keys:?}"))
                + 1
        } else {
            character.len_utf8()
        };
        let (token, rest) = keys.split_at(len);
        keys = rest;

        Some(token)
    })
}

/// Splits a Neovim-style key sequence into `(KeyCode, KeyModifiers)` pairs.
fn parse_keys(keys: &str) -> impl Iterator<Item = (KeyCode, KeyModifiers)> + '_ {
    split_keys(keys).map(
        |token| match token.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
            Some(name) => parse_key_token(name),
            None => (
                KeyCode::Char(token.chars().next().expect("a non-empty key token")),
                KeyModifiers::NONE,
            ),
        },
    )
}

/// Parses the contents of a `<...>` key token, such as `esc`, `enter`, `s-left` or `c-z`.
fn parse_key_token(token: &str) -> (KeyCode, KeyModifiers) {
    let lower = token.to_ascii_lowercase();

    match lower.as_str() {
        "esc" => (KeyCode::Esc, KeyModifiers::NONE),
        "enter" | "cr" => (KeyCode::Enter, KeyModifiers::NONE),
        "bs" | "backspace" => (KeyCode::Backspace, KeyModifiers::NONE),
        "tab" => (KeyCode::Tab, KeyModifiers::NONE),
        "s-tab" => (KeyCode::BackTab, KeyModifiers::SHIFT),
        "space" => (KeyCode::Char(' '), KeyModifiers::NONE),
        "up" => (KeyCode::Up, KeyModifiers::NONE),
        "down" => (KeyCode::Down, KeyModifiers::NONE),
        "left" => (KeyCode::Left, KeyModifiers::NONE),
        "right" => (KeyCode::Right, KeyModifiers::NONE),
        "s-up" => (KeyCode::Up, KeyModifiers::SHIFT),
        "s-down" => (KeyCode::Down, KeyModifiers::SHIFT),
        "s-left" => (KeyCode::Left, KeyModifiers::SHIFT),
        "s-right" => (KeyCode::Right, KeyModifiers::SHIFT),
        "home" => (KeyCode::Home, KeyModifiers::NONE),
        "end" => (KeyCode::End, KeyModifiers::NONE),
        "pageup" => (KeyCode::PageUp, KeyModifiers::NONE),
        "pagedown" => (KeyCode::PageDown, KeyModifiers::NONE),
        "del" | "delete" => (KeyCode::Delete, KeyModifiers::NONE),
        "lt" => (KeyCode::Char('<'), KeyModifiers::NONE),
        _ => {
            if let Some(rest) = lower.strip_prefix("c-")
                && let Ok(character) = rest.chars().exactly_one()
            {
                return (KeyCode::Char(character), KeyModifiers::CONTROL);
            }
            if let Some(rest) = lower.strip_prefix("a-")
                && let Ok(character) = rest.chars().exactly_one()
            {
                return (KeyCode::Char(character), KeyModifiers::ALT);
            }

            panic!("unknown key token <{token}>");
        }
    }
}

/// What stands in for the clipboards in [`TestApp`].
type Clipboard = dyn FnMut(&str) -> Result<(), YankError> + Send;

/// How long a test waits for the app before it fails, so that a hang fails the test instead of blocking it.
const TIMEOUT: Duration = Duration::from_secs(20);
