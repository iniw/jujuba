//! Runs jujuba headlessly, so that a test can drive it as a user does and check what it shows.
//!
//! [`Harness::launch`] starts the real app, with its runtime and workers, on ratatui's [`TestBackend`], on a repository
//! that the test built, for example with `repo-fixture`. The test sends keys, and the methods that send them wait until
//! the app is idle: until no work that the app asked for is still running, the app handled every result, and no timer
//! that the app waits for is pending. Like the binary, the harness handles each result with the results that wait
//! behind it, does what they ask of the host through the same worklist, and draws a frame whenever the app's state
//! changed. Work that the app didn't ask for, such as a change that the watcher reports after the test wrote a file,
//! can arrive later, so [`Harness::wait_for`] waits until the screen shows a text.
//!
//! The app runs on a virtual clock, which stands still while the app works, so that no test depends on how fast the
//! machine runs. The harness doesn't wait for the app's timers, such as the delay before the app saves a draft: once
//! no work is running, it moves the clock ahead to the next timer, as if the time had passed. The app then sees the
//! same times as on a machine that does all its work at once.
//!
//! Each test must run on a Tokio runtime with several threads, such as `#[tokio::test(flavor = "multi_thread")]`,
//! because the app's work runs on spawned tasks and blocking threads.

use std::{
    convert::Infallible,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crossterm::event::{
    Event as TerminalEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use futures::FutureExt as _;
use itertools::Itertools as _;
use jujuba::{
    Clock, EditorError, Event, Options, POSITION_BACKGROUND, ReviewRange, SELECTION_BACKGROUND, Session, Shutdown,
    SizeLimits, YankError,
};
use ratatui::{Terminal, backend::TestBackend, layout::Position, style::Style};
use tempfile::TempDir;

#[cfg(test)]
mod tests;

/// The app on a test backend.
pub struct Harness {
    session: Session<TestBackend>,
    shutdown: Shutdown,
    host: Host,

    /// The state directory that [`Harness::launch`] created, which holds the database until the harness is dropped.
    _state_dir: Option<TempDir>,

    /// The directory that stands in for jj's directory of the repositories' configs, where the app creates the config
    /// ID of the repository, so that the tests don't write to the user's config directory.
    _repo_configs_dir: TempDir,

    /// Whether the app asked to quit.
    quit: bool,
}

impl Harness {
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

    /// The options of [`launch`](Self::launch): the workspace at `path`, reviewing the range of the last run or else
    /// the default range, `trunk()..heads(@::)`, with jj's configuration from the environment but without the user's
    /// config files, the default size limits, 256 colours, the first start on the newest commit rather than on the
    /// commit of the first unreviewed item, the database under `state_dir`, and a virtual clock.
    pub fn options(path: &Path, state_dir: &Path) -> Options {
        Options {
            path: path.to_owned(),
            review_range: ReviewRange::Range { base: None, head: None },
            jj_config: repo::Config::from_environment().with_user_config([]),
            limits: SizeLimits::default(),
            unreviewed_at_first_start: false,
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

    /// Presses the keys of the characters of `keys`, one after the other, such as `"%yd"`, and waits until the app is
    /// idle.
    pub async fn keys(&mut self, keys: &str) {
        for character in keys.chars() {
            self.send_key(KeyCode::Char(character), KeyModifiers::NONE);
        }
        self.settle().await;
    }

    /// Presses `code`, such as [`KeyCode::Esc`], and waits until the app is idle.
    pub async fn key(&mut self, code: KeyCode) {
        self.send_key(code, KeyModifiers::NONE);
        self.settle().await;
    }

    /// Presses `character` with control held, such as `ctrl-r`, and waits until the app is idle.
    pub async fn ctrl(&mut self, character: char) {
        self.send_key(KeyCode::Char(character), KeyModifiers::CONTROL);
        self.settle().await;
    }

    /// Types `text` into the open text input, character by character, and waits until the app is idle.
    pub async fn type_text(&mut self, text: &str) {
        for character in text.chars() {
            let code = if character == '\n' {
                KeyCode::Enter
            } else {
                KeyCode::Char(character)
            };
            self.send_key(code, KeyModifiers::NONE);
        }
        self.settle().await;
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

    /// Handles the events that arrive until the screen shows `text`, and returns the screen.
    ///
    /// # Panics
    ///
    /// If the screen doesn't show `text` within the timeout.
    pub async fn wait_for(&mut self, text: &str) -> Screen {
        self.wait_until(|screen| screen.contains(text)).await
    }

    /// Handles the events that arrive until `done` accepts the screen, and returns the screen.
    ///
    /// # Panics
    ///
    /// If `done` doesn't accept the screen within the timeout.
    pub async fn wait_until(&mut self, mut done: impl FnMut(&Screen) -> bool) -> Screen {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let screen = self.screen();
            if done(&screen) {
                return screen;
            }

            let Some(event) = self.next_event(deadline).await else {
                panic!("the screen didn't change as expected in time:\n{screen}");
            };
            self.handle_queued(event);
        }
    }

    /// Handles the events that arrive until `done` accepts the app's state, as the last frame showed it.
    ///
    /// # Panics
    ///
    /// If `done` doesn't accept the state within the timeout.
    pub async fn wait_until_app(&mut self, mut done: impl FnMut(&jujuba::App) -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            self.draw();
            if done(self.app()) {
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

    /// Handles the events that wait now, if any, and draws a frame if the state changed, as the binary does with a
    /// burst of results, such as the diffs that the cache has for a key's requests.
    pub fn handle_waiting(&mut self) {
        if let Some(event) = self.session.next_event().now_or_never() {
            self.handle_queued(event);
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

    /// The app's state, as the last frame showed it. Every event that the harness handles draws a frame if the state
    /// changed.
    pub fn app(&self) -> &jujuba::App {
        self.session.app()
    }

    /// Draws a frame.
    pub fn draw(&mut self) {
        self.session.draw().expect("the test backend never fails");
    }

    /// Draws a frame and returns the screen.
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

    /// Draws a frame and returns the symbol and the style of each cell of the screen, by row.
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

/// What stands in for the binary's host. The editor leaves a comment's text as it is, and a stopped process continues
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

impl jujuba::Host<TestBackend> for Host {
    type Error = Infallible;

    fn yank(&mut self, text: String) -> Option<Result<(), YankError>> {
        let result = (self.clipboard)(&text);
        self.yanked.push(text);

        Some(result)
    }

    async fn edit(
        &mut self,
        _: &mut Session<TestBackend>,
        text: String,
    ) -> Result<Result<String, EditorError>, Infallible> {
        Ok(Ok(text))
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

/// What stands in for the clipboards in [`Harness`].
type Clipboard = dyn FnMut(&str) -> Result<(), YankError> + Send;

/// How long a test waits for the app before it fails, so that a hang fails the test instead of blocking it.
const TIMEOUT: Duration = Duration::from_secs(20);
