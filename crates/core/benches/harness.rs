//! Headless [`Session`] driver for benchmarks, built on `jujuba_core`'s public API so `tests` stays `#[cfg(test)]`.

#![allow(dead_code)]

use std::{
    convert::Infallible,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crossterm::event::{Event as TerminalEvent, KeyCode, KeyEvent, KeyModifiers};
use futures::FutureExt as _;
use jujuba_core::{
    Clock, EditorError, Event, Host, Options, ReviewRange, Session, Shutdown, SizeLimits, TextEditRequest, YankError,
};
use ratatui::{Terminal, backend::TestBackend};
use tempfile::TempDir;

/// The app on a [`TestBackend`] for benchmarks.
pub struct BenchApp {
    session: Session<TestBackend>,
    _shutdown: Shutdown,
    host: BenchHost,
    _state_dir: Option<TempDir>,
    _repo_configs_dir: TempDir,
}

impl BenchApp {
    /// Starts the app on the workspace at `path` with a new state directory, and waits until it is idle.
    pub async fn launch(path: &Path) -> Self {
        let state_dir = TempDir::new().expect("the temporary directory can be created");
        let mut harness = Self::launch_with(Self::options(path, state_dir.path())).await;
        harness._state_dir = Some(state_dir);

        harness
    }

    /// Starts the app with `options`, and waits until it is idle.
    pub async fn launch_with(mut options: Options) -> Self {
        let repo_configs_dir = TempDir::new().expect("the temporary directory can be created");
        options.jj_config = options
            .jj_config
            .with_repo_configs_dir(repo_configs_dir.path().to_owned());
        let terminal = Terminal::new(TestBackend::new(SIZE.0, SIZE.1)).expect("the test backend never fails");
        let (session, shutdown) = Session::start(options, terminal);

        let mut harness = Self {
            session,
            _shutdown: shutdown,
            host: BenchHost,
            _state_dir: None,
            _repo_configs_dir: repo_configs_dir,
        };
        harness.settle().await;

        harness
    }

    /// Default benchmark options for the workspace at `path` with state under `state_dir`.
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

    /// Presses each group of keys in `keys`, waiting until the app is idle after each group.
    pub async fn keys<I, S>(&mut self, keys: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        for group in keys {
            for code in parse_keys(group.as_ref()) {
                self.handle(Event::Terminal(TerminalEvent::Key(KeyEvent::new(
                    code,
                    KeyModifiers::NONE,
                ))));
            }

            self.settle().await;
        }
    }

    /// Resizes the screen to `width` columns and `height` rows and draws a frame.
    pub fn resize(&mut self, width: u16, height: u16) {
        self.session.terminal_mut().backend_mut().resize(width, height);
        self.draw();
    }

    /// Handles `event` and draws a frame if the state changed.
    pub fn handle(&mut self, event: Event) {
        let Ok(_) = self
            .session
            .handle_with(event, &mut self.host)
            .now_or_never()
            .expect("the bench host does its work at once");

        if self.session.needs_redraw() {
            self.draw();
        }
    }

    /// Handles the next waiting runtime event and any queued behind it, drawing if the state changed.
    pub fn handle_waiting(&mut self) {
        if let Some(event) = self.session.next_event().now_or_never() {
            self.handle_queued(event);
        }
    }

    /// Waits for the next runtime result without handling it.
    pub async fn next_result(&mut self) -> Event {
        tokio::time::timeout(TIMEOUT, self.session.next_event())
            .await
            .expect("a result arrives in time")
    }

    /// Handles events and virtual timers until the app is idle.
    pub async fn settle(&mut self) {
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
        }
    }

    /// Draws a frame.
    pub fn draw(&mut self) {
        self.session.draw().expect("the test backend never fails");
    }

    /// Draws a frame and returns the rendered screen text.
    pub fn screen(&mut self) -> String {
        self.draw();

        let buffer = self.session.terminal().backend().buffer();
        let width = usize::from(buffer.area.width);
        let mut text = String::new();

        for row in buffer.content.chunks(width) {
            let start = text.len();

            for cell in row {
                text.push_str(cell.symbol());
            }

            text.truncate(start + text[start..].trim_end().len());
            text.push('\n');
        }

        text
    }

    fn handle_queued(&mut self, event: Event) {
        let Ok(_) = self
            .session
            .handle_with_queued(event, &mut self.host)
            .now_or_never()
            .expect("the bench host does its work at once");

        if self.session.needs_redraw() {
            self.draw();
        }
    }
}

struct BenchHost;

impl Host<TestBackend> for BenchHost {
    type Error = Infallible;

    fn yank(&mut self, _: String) -> Option<Result<(), YankError>> {
        Some(Ok(()))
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
        _: PathBuf,
        _: u32,
    ) -> Result<Result<(), EditorError>, Infallible> {
        Ok(Ok(()))
    }

    async fn suspend(&mut self, _: &mut Session<TestBackend>) -> Result<(), Infallible> {
        Ok(())
    }
}

/// Parses plain characters and `<bs>`/`<enter>` tokens used by benchmark key sequences.
fn parse_keys(mut input: &str) -> impl Iterator<Item = KeyCode> + '_ {
    std::iter::from_fn(move || {
        if input.is_empty() {
            return None;
        }

        if let Some(rest) = input.strip_prefix('<')
            && let Some((token, after)) = rest.split_once('>')
        {
            let code = match token {
                "bs" => KeyCode::Backspace,
                "enter" => KeyCode::Enter,
                other => panic!("unsupported benchmark key token <{other}>"),
            };
            input = after;

            return Some(code);
        }

        let mut chars = input.chars();
        let character = chars.next()?;
        input = chars.as_str();

        Some(KeyCode::Char(character))
    })
}

const SIZE: (u16, u16) = (120, 30);
const TIMEOUT: Duration = Duration::from_secs(20);
