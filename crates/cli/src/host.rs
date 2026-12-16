//! Runs a [`Session`] on the real terminal, bridging terminal events, signals, the clipboard and `$EDITOR`.

use std::{
    io::{self, Stdout},
    panic,
    path::PathBuf,
    time::Duration,
};

use crossterm::event::EventStream;
use futures::StreamExt as _;
use jujuba_core::{EditorError, Event, Host, Options, Session, TextEditRequest, YankError};
use ratatui::{Terminal, backend::CrosstermBackend};
use tokio::time::{Instant, sleep_until};

use crate::{
    clipboard::Clipboard,
    editor::Editor,
    signals::{self, Signals},
    terminal::{self, TerminalMode},
};

/// Runs jujuba on the terminal until the user quits or a termination signal arrives, restoring the terminal and
/// waiting for the review store to flush on every exit path.
pub async fn run(options: Options) -> Result<(), Error> {
    let log_path = options.state_dir.join("jujuba").join("jujuba.log");
    let log = terminal::open_log(&log_path).map_err(|source| Error::Log { path: log_path, source })?;
    let mode = TerminalMode::enter(log).map_err(Error::Terminal)?;
    let terminal = Terminal::new(CrosstermBackend::new(io::stdout())).map_err(Error::Terminal)?;
    let (session, shutdown) = Session::start(options, terminal);

    // The UI runs on a task of its own, so that a panic in it only unwinds that task. The store still applies the
    // review's last changes then, because dropping the session, which also happens when the task panics, tells the
    // store to close.
    let ui = tokio::spawn(TerminalHost::run(session, mode)).await;
    shutdown.wait().await;

    // The panics that happened while the terminal was in jujuba's mode, such as those of workers that the app caught,
    // are printed now that the terminal is restored.
    for message in terminal::take_panics() {
        eprintln!("{message}");
    }

    match ui {
        Ok(result) => result,
        Err(error) => panic::resume_unwind(error.into_panic()),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Failed to open the log file {}", path.display())]
    Log {
        path: PathBuf,

        #[source]
        source: io::Error,
    },

    #[error("Failed to set up the terminal")]
    Terminal(#[source] io::Error),

    #[error("Failed to listen for the termination signals")]
    Signals(#[source] io::Error),

    #[error("Failed to read from the terminal")]
    Input(#[source] io::Error),

    #[error("Failed to suspend")]
    Suspend(#[source] io::Error),

    #[error("Failed to draw")]
    Draw(#[source] io::Error),
}

/// What the binary does for the app: the terminal in jujuba's mode and its events, the signals and the clipboard.
struct TerminalHost {
    mode: TerminalMode,

    /// The events of the terminal, dropped before another program uses the terminal and recreated after.
    events: Option<EventStream>,

    signals: Signals,
    clipboard: Clipboard,
}

impl TerminalHost {
    /// Handles events and draws frames until the user quits or a signal asks the app to end.
    async fn run(mut session: Session<CrosstermBackend<Stdout>>, mode: TerminalMode) -> Result<(), Error> {
        /// The shortest time between two frames, so that a burst of events draws at most one frame per refresh of a
        /// 60 Hz display.
        const FRAME_INTERVAL: Duration = Duration::from_micros(16_667);

        let mut host = Self {
            mode,
            events: Some(EventStream::new()),
            signals: Signals::listen().map_err(Error::Signals)?,
            clipboard: Clipboard::new(),
        };
        let mut last_frame = Instant::now() - FRAME_INTERVAL;

        loop {
            let next_frame = session.needs_redraw().then_some(last_frame + FRAME_INTERVAL);

            // Drawing comes first, so that a stream of events can't hold back the frame that shows them.
            let flow = tokio::select! {
                biased;

                () = sleep_until(next_frame.unwrap_or_else(Instant::now)), if next_frame.is_some() => {
                    session.draw().map_err(Error::Draw)?;
                    last_frame = Instant::now();
                    continue;
                }

                event = host.events.as_mut().expect("events stream is active in the event loop").next() => {
                    let event = match event {
                        Some(Ok(event)) => Event::Terminal(event),
                        Some(Err(error)) => return Err(Error::Input(error)),
                        // The terminal closed.
                        None => Event::Terminate,
                    };
                    session.handle_with(event, &mut host).await?
                }

                () = host.signals.recv() => session.handle_with(Event::Terminate, &mut host).await?,

                yanked = host.clipboard.yanked() => session.handle_with(Event::Yanked(yanked), &mut host).await?,

                event = session.next_event() => session.handle_with_queued(event, &mut host).await?,
            };

            if flow.is_break() {
                return Ok(());
            }
        }
    }

    async fn in_editor<T>(
        &mut self,
        session: &mut Session<CrosstermBackend<Stdout>>,
        editor: impl Future<Output = T>,
    ) -> Result<T, Error> {
        let result = self.in_foreground(session, editor).await?;
        self.signals.forget_interrupts().map_err(Error::Signals)?;

        Ok(result)
    }

    /// Runs `program`, such as an editor, with the terminal in its normal mode, and gives the terminal back to the app
    /// after.
    async fn in_foreground<T>(
        &mut self,
        session: &mut Session<CrosstermBackend<Stdout>>,
        program: impl Future<Output = T>,
    ) -> Result<T, Error> {
        // Drop the stream before suspending so its thread stops reading from the terminal and releases crossterm's
        // reader lock before `EventStream::new()` is called again.
        self.events = None;
        self.mode.suspend().map_err(Error::Terminal)?;
        let output = program.await;
        self.mode.resume().map_err(Error::Terminal)?;
        session.terminal_mut().clear().map_err(Error::Draw)?;
        self.events = Some(EventStream::new());

        Ok(output)
    }
}

impl Host<CrosstermBackend<Stdout>> for TerminalHost {
    type Error = Error;

    fn yank(&mut self, text: String) -> Option<Result<(), YankError>> {
        // The loop passes the result on once the clipboard has it, and keeps drawing and reading keys meanwhile.
        self.clipboard.yank(text);

        None
    }

    async fn edit(
        &mut self,
        session: &mut Session<CrosstermBackend<Stdout>>,
        edit: TextEditRequest,
    ) -> Result<Result<String, EditorError>, Error> {
        self.in_editor(session, Editor::from_environment().edit(edit)).await
    }

    async fn open(
        &mut self,
        session: &mut Session<CrosstermBackend<Stdout>>,
        path: PathBuf,
        line: u32,
    ) -> Result<Result<(), EditorError>, Error> {
        self.in_editor(session, Editor::from_environment().open(&path, line, None))
            .await
    }

    async fn suspend(&mut self, session: &mut Session<CrosstermBackend<Stdout>>) -> Result<(), Error> {
        self.in_foreground(session, signals::suspend())
            .await?
            .map_err(Error::Suspend)
    }
}
