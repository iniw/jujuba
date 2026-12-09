//! jujuba, a terminal app for reviewing what AI agents write in a jj repository.
//!
//! The app is Elm-like: its state turns each [`Event`] into a new state and the effects that it asks for, without
//! doing any I/O. A runtime performs the effects on tasks and worker threads and sends their results back as events,
//! and the view draws the state with ratatui. A [`Session`] puts the three together on a terminal, which the binary and
//! the test harness both drive.

use std::{collections::VecDeque, ops::ControlFlow, path::PathBuf};

use crossterm::event::{Event as TerminalEvent, MouseEventKind};
use ratatui::{Terminal, backend::Backend, style::Color};
use review::CommentId;

use crate::{app::Effect, runtime::Runtime};
pub use crate::{
    app::{
        App, ChangesReview, EditorError, ErrorChain, Event, LoadFailure, StoredReview, WorkspaceInfo, YankError, models,
    },
    app::{
        Emptied, EvolutionPlace, Focused, HighlightedRevset, HunkRef, Info, ListItem, MarkCount, Notice,
        OpenInEditorError, Pane, PaneVisibility, Place, Pulse, ReviewTarget, SearchKind, SearchMatch, SearchQuery,
        SplitMode, TargetError, Unavailability, ViewOptions, Warning,
    },
    commits::FileStatus,
    content::SizeLimits,
    runtime::{Clock, Shutdown},
    tests::{Screen, TestApp},
};

mod app;
mod commits;
mod content;
mod runtime;
pub mod tests;
mod view;

/// The app, its runtime and the terminal that it draws on.
pub struct Session<B: Backend> {
    app: App,
    runtime: Runtime,
    terminal: Terminal<B>,

    /// What the view keeps between frames.
    view: view::ViewState,
}

impl<B: Backend> Session<B> {
    /// Starts the app on `terminal`, and starts the work that loads the review. The host must wait for the returned
    /// [`Shutdown`] after the session ends, also after a panic, so that the review's last changes are saved.
    pub fn start(options: Options, terminal: Terminal<B>) -> (Self, Shutdown) {
        let (runtime, shutdown) = Runtime::new(options.path, options.jj_config, options.limits, options.clock);
        let (app, effects) = App::new(
            options.review_range,
            options.limits,
            options.truecolor,
            options.unreviewed_at_first_start,
            options.state_dir,
            CommentId::generate,
            runtime.now(),
        );
        let mut session = Self {
            app,
            runtime,
            terminal,
            view: view::ViewState::default(),
        };
        for effect in effects {
            session.runtime.perform(effect);
        }

        (session, shutdown)
    }

    /// Updates the app with `event`, performs the effects that it asks for, and returns what the host must do.
    ///
    /// It must be called inside a Tokio runtime, because the runtime spawns the work of the effects on it.
    pub fn handle(&mut self, event: Event) -> Vec<HostRequest> {
        let now = self.runtime.now();
        // The frame at the end of the hold draws the state's panes, which the screen doesn't show yet.
        if matches!(event, Event::Wake) && self.view.hold.has_ended(now.instant) {
            self.app.redraw();
        }
        // A click or a drag on a pane that shows an earlier frame would hit what the state lays out there, which the
        // screen doesn't show, so it does nothing.
        if let Event::Terminal(TerminalEvent::Mouse(mouse)) = &event
            && matches!(mouse.kind, MouseEventKind::Down(_) | MouseEventKind::Drag(_))
            && self.view.hold.covers(mouse.column, mouse.row)
        {
            return Vec::new();
        }
        let effects = self.app.update(event, now);
        for scroll in self.app.take_side_scrolls() {
            self.view.side_scrolls.apply(scroll);
        }

        effects
            .into_iter()
            .filter_map(|effect| self.runtime.perform(effect))
            .collect()
    }

    /// Handles `event` as [`handle`](Self::handle) does, and has `host` do what the app asks of it. The results that
    /// the host has at once are handled in turn, in the order of the requests, and so are their own requests. Returns
    /// [`ControlFlow::Break`] once the user quit, which drops the requests that are left.
    pub async fn handle_with<H: Host<B>>(&mut self, event: Event, host: &mut H) -> Result<ControlFlow<()>, H::Error> {
        let mut requests = VecDeque::from(self.handle(event));
        while let Some(request) = requests.pop_front() {
            let result = match request {
                HostRequest::Quit => return Ok(ControlFlow::Break(())),
                HostRequest::Yank(text) => host.yank(text).map(Event::Yanked),
                HostRequest::EditComment(text) => Some(Event::CommentEdited(host.edit(self, text).await?)),
                HostRequest::OpenFile { path, line } => {
                    Some(Event::FileEditorExited(host.open(self, path, line).await?))
                }
                HostRequest::Suspend => {
                    host.suspend(self).await?;
                    None
                }
            };
            if let Some(result) = result {
                requests.extend(self.handle(result));
            }
        }

        Ok(ControlFlow::Continue(()))
    }

    /// Waits for the next result of the runtime's work, the next notification of the watcher, or the next timer that
    /// the app asked for.
    pub async fn next_event(&mut self) -> Event {
        self.runtime.next_event().await
    }

    /// Handles `event`, which [`next_event`](Self::next_event) returned, and then the events that wait behind it now,
    /// but none that arrive meanwhile, as [`handle_with`](Self::handle_with) does. A host that calls it for each such
    /// event draws a burst of results, such as the diffs of a new stack, in the frame after the burst rather than in
    /// frames that show parts of it.
    pub async fn handle_with_queued<H: Host<B>>(
        &mut self,
        event: Event,
        host: &mut H,
    ) -> Result<ControlFlow<()>, H::Error> {
        if self.handle_with(event, host).await?.is_break() {
            return Ok(ControlFlow::Break(()));
        }
        // They include the events that `event` led to, such as the diffs that the cache had.
        for event in self.runtime.queued_events() {
            if self.handle_with(event, host).await?.is_break() {
                return Ok(ControlFlow::Break(()));
            }
        }

        Ok(ControlFlow::Continue(()))
    }

    /// Waits for the next result of the runtime's work or notification of the watcher, or returns `None` when no work
    /// that the app asked for is running anymore.
    pub async fn next_event_or_idle(&mut self) -> Option<Event> {
        self.runtime.next_event_or_idle().await
    }

    /// Whether no work that the app asked for is still running.
    pub fn is_idle(&self) -> bool {
        self.runtime.is_idle()
    }

    /// Whether the app waits for a timer to draw a frame that depends on the time, such as the next frame of an
    /// animation, so that it isn't idle until the timer fires.
    pub fn awaits_timer(&self) -> bool {
        self.runtime.awaits_timer()
    }

    /// Moves the app's [virtual clock](Clock::Virtual) ahead to the next timer that the app asked for, as if the time
    /// until then had passed, and returns the event of the timers that fire then, or `None` without a timer or on the
    /// system's clock. A host that drives the app faster than the time passes, such as a test, calls it rather than
    /// waiting for the timer.
    pub fn skip_to_next_timer(&mut self) -> Option<Event> {
        self.runtime.skip_to_next_timer()
    }

    /// Whether the state changed since the last frame.
    pub fn needs_redraw(&self) -> bool {
        self.app.needs_redraw()
    }

    /// Draws a frame, in the size that the terminal has now, and then performs the effects that preparing the frame
    /// asked for, such as the highlights of the rows that came into view.
    pub fn draw(&mut self) -> Result<(), B::Error> {
        let (app, view) = (&mut self.app, &mut self.view);
        let now = self.runtime.now();
        self.terminal.draw(|frame| {
            app.prepare_frame(frame.area(), now);
            view::draw(app, frame, view);
        })?;
        app.frame_drawn();
        // The frame at the end of the hold draws the state's panes, complete or not.
        let hold_end = view.hold.ends_in(now.instant).map(Effect::WakeAfter);
        for effect in app.take_effects().into_iter().chain(hold_end) {
            self.runtime.perform(effect);
        }

        Ok(())
    }

    /// The app's state as of the last event, whose derived data is up to date as of the last frame.
    pub fn app(&self) -> &App {
        &self.app
    }

    /// The terminal, for example to read the screen in a test.
    pub fn terminal(&self) -> &Terminal<B> {
        &self.terminal
    }

    /// The terminal, for example to clear it after another program used it.
    pub fn terminal_mut(&mut self) -> &mut Terminal<B> {
        &mut self.terminal
    }
}

/// What the app reviews, how it reads the repository, and where it keeps the review.
#[derive(Debug)]
pub struct Options {
    /// A directory inside the workspace to review.
    pub path: PathBuf,

    pub review_range: ReviewRange,

    /// Where jj's configuration comes from.
    pub jj_config: repo::Config,

    /// The file sizes above which the diffs leave out the details that would cost too much.
    pub limits: SizeLimits,

    /// Whether the terminal draws 24-bit colours, as `COLORTERM` says, rather than 256.
    pub truecolor: bool,

    /// Whether the app selects the commit of the first unreviewed item at its first start in a repository, without a
    /// view state to restore, rather than starting on the newest commit.
    pub unreviewed_at_first_start: bool,

    /// The directory of the user's application state, such as `~/.local/state`. The database of each repository's
    /// review is in its `jujuba` directory.
    pub state_dir: PathBuf,

    pub clock: Clock,
}

/// What the app reviews at start.
#[derive(Debug)]
pub enum ReviewRange {
    /// The commits of the range from `base` to `head`, which default to `trunk()` and the tips of the working-copy
    /// commit's branch. Without either, the app goes back to what the user reviewed in the last run.
    Range {
        base: Option<repo::Revset>,
        head: Option<repo::Revset>,
    },

    /// The branch of the local bookmark with this name, as [`repo::Range::branch`] names it.
    Branch(String),
}

/// What a [`Session`] needs its host, the terminal's owner, to do after an event. [`Session::handle_with`] passes each
/// request to the [`Host`] method of the same name, and the result back to the app.
#[derive(Debug, PartialEq, Eq)]
pub enum HostRequest {
    /// The user quit.
    Quit,

    Yank(String),
    EditComment(String),
    OpenFile {
        path: PathBuf,
        line: u32,
    },
    Suspend,
}

/// The work that a [`Session`]'s host does for the app because it needs the terminal or the system, such as `$EDITOR`
/// and the clipboard.
pub trait Host<B: Backend> {
    /// What keeps the host from going on, such as a terminal that it can't take back from the editor.
    type Error;

    /// Starts putting `text` on the clipboard, and returns the result if the host has it at once. Otherwise the host
    /// passes the result to the session as [`Event::Yanked`] once it has it.
    fn yank(&mut self, text: String) -> Option<Result<(), YankError>>;

    /// Lets the user edit `text` in `$EDITOR`, which has the terminal meanwhile, and returns the edited text.
    fn edit(
        &mut self,
        session: &mut Session<B>,
        text: String,
    ) -> impl Future<Output = Result<Result<String, EditorError>, Self::Error>>;

    /// Opens the file at `path`, an absolute path, in `$EDITOR` at the line `line`, counted from 1, and returns once
    /// the editor exits. The editor has the terminal meanwhile.
    fn open(
        &mut self,
        session: &mut Session<B>,
        path: PathBuf,
        line: u32,
    ) -> impl Future<Output = Result<Result<(), EditorError>, Self::Error>>;

    /// Stops the process, as ctrl-z does in a shell, with the terminal in its normal mode, and returns once the shell
    /// continued it.
    fn suspend(&mut self, session: &mut Session<B>) -> impl Future<Output = Result<(), Self::Error>>;
}

/// The style that the syntax highlighting gives text of `kind`, by which a test can check the highlighted rows.
pub fn syntax_style(kind: syntax::Kind) -> ratatui::style::Style {
    view::theme::syntax(kind)
}

/// The background of the selected rows, by which a test can tell them.
pub const SELECTION_BACKGROUND: Color = view::SELECTION_BACKGROUND;

/// The background of the rows that hold the position, by which a test can tell them.
pub const POSITION_BACKGROUND: Color = view::POSITION_BACKGROUND;

/// The background of the changed text of an added row, by which a test can tell what a diff mode highlights.
pub const ADDED_CHANGE_BACKGROUND: Color = view::ADDED_CHANGE_BACKGROUND;

/// The colour of the focus border, by which a test can tell which element has the focus.
pub const FOCUS_BORDER_COLOR: Color = view::FOCUS_BORDER_COLOR;

/// The background of a match of the search, by which a test can tell the matches.
pub const MATCH_BACKGROUND: Color = view::MATCH_BACKGROUND;

/// The colour of the bar of the comment that the next `cd` deletes, by which a test can tell it.
pub const NEXT_DELETED_COMMENT_COLOR: Color = view::NEXT_DELETED_COMMENT_COLOR;
