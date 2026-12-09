use std::{
    env,
    ffi::OsString,
    fs::{self, File},
    io::{self, Stdout, Write as _},
    os::unix::fs::PermissionsExt as _,
    panic,
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};

use clap::Parser;
use crossterm::event::EventStream;
use etcetera::BaseStrategy as _;
use futures::StreamExt as _;
use itertools::Itertools as _;
use jujuba::{
    Clock, EditorError, ErrorChain, Event, Host, Options, ReviewRange, Session, SizeLimits, TextEditRequest, YankError,
};
use ratatui::{Terminal, backend::CrosstermBackend};
use tokio::{
    signal::unix::{Signal, SignalKind, signal},
    time::{Instant, sleep_until},
};
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthChar as _;

use crate::{clipboard::Clipboard, terminal::TerminalMode};

mod clipboard;
mod terminal;

#[cfg(test)]
#[path = "main/tests.rs"]
mod tests;

/// Reviews what AI agents write in a jj repository.
///
/// Without `--base`, `--head` and `--branch`, jujuba reviews what it reviewed in its last run in the workspace, or else
/// `trunk()..heads(@::)`.
#[derive(Parser)]
#[command(name = "jjb", version)]
struct Cli {
    /// A directory inside the workspace to review.
    #[arg(default_value = ".")]
    path: PathBuf,

    /// The revset that the range under review starts after, as in `base..head`. When only `--head` is set, the base is
    /// `trunk()`.
    #[arg(long, value_name = "REVSET")]
    base: Option<String>,

    /// The revset that the range under review ends at. When only `--base` is set, the head is `heads(@::)`, the tips
    /// of the working-copy commit's branch.
    #[arg(long, value_name = "REVSET")]
    head: Option<String>,

    /// The local bookmark whose branch to review, as its pull request shows it: from the bookmark down to, and without,
    /// the nearest ancestors that carry a bookmark or are in `trunk()`.
    #[arg(long, value_name = "NAME", conflicts_with_all = ["base", "head"])]
    branch: Option<String>,
}

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("Failed to find the home directory, under which the review is saved")]
    StateDir(#[from] etcetera::HomeDirError),

    #[error("Failed to start the async runtime")]
    Runtime(#[source] io::Error),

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

/// The signals that end the app as quitting does: those of `kill`, of a closed terminal, and the interrupt and quit
/// signals, which reach the app only while another program has the terminal or from another terminal, since raw mode
/// turns the keys into key events.
struct Signals {
    terminate: Signal,
    hang_up: Signal,
    interrupt: Signal,
    quit: Signal,
}

impl Signals {
    fn listen() -> io::Result<Self> {
        Ok(Self {
            terminate: signal(SignalKind::terminate())?,
            hang_up: signal(SignalKind::hangup())?,
            interrupt: signal(SignalKind::interrupt())?,
            quit: signal(SignalKind::quit())?,
        })
    }

    /// Waits for the next signal.
    async fn recv(&mut self) {
        tokio::select! {
            _ = self.terminate.recv() => {}
            _ = self.hang_up.recv() => {}
            _ = self.interrupt.recv() => {}
            _ = self.quit.recv() => {}
        }
    }

    /// Forgets the interrupt and quit signals that arrived while another program had the terminal: the terminal sends
    /// them to every program of its foreground process group, and the keys that sent them were meant for that program,
    /// as git ignores them while the editor runs. A new listener doesn't receive the signals that arrived before it.
    fn forget_interrupts(&mut self) -> io::Result<()> {
        self.interrupt = signal(SignalKind::interrupt())?;
        self.quit = signal(SignalKind::quit())?;

        Ok(())
    }
}

/// The user's editor, as a command line that may have arguments.
struct Editor(String);

impl Editor {
    /// `$VISUAL`, or else `$EDITOR`, or else `vi`.
    fn from_environment() -> Self {
        let command = ["VISUAL", "EDITOR"]
            .into_iter()
            .find_map(|name| env::var(name).ok().filter(|editor| !editor.trim().is_empty()))
            .unwrap_or_else(|| "vi".to_owned());

        Self(command)
    }

    async fn edit(&self, edit: TextEditRequest) -> Result<String, EditorError> {
        let mut file = tempfile::Builder::new()
            .prefix("jujuba-")
            .suffix(edit.suffix)
            .tempfile()?;
        // Terminate the last line so that an empty last line in the input also exists in the editor.
        writeln!(file, "{}", edit.text)?;
        file.flush()?;

        let prefix = edit
            .text
            .split('\n')
            .nth(edit.cursor.line.index() as usize)
            .and_then(|line| line.get(..edit.cursor.byte));
        self.open(file.path(), edit.cursor.line.get(), prefix).await?;

        let edited = tokio::fs::read_to_string(file.path()).await?;

        Ok(edited.lines().join("\n"))
    }

    /// Opens `path` and waits for the editor to exit. For a temporary file, `prefix` is the part of its cursor line
    /// before the cursor.
    async fn open(&self, path: &Path, line: u32, prefix: Option<&str>) -> Result<(), EditorError> {
        // The shell splits the configured command line, as Git does.
        let status = tokio::process::Command::new("sh")
            .arg("-c")
            .arg(format!("{} \"$@\"", self.0))
            .arg("jjb")
            .args(self.location_arguments(path, line, prefix))
            .status()
            .await?;
        if !status.success() {
            return Err(EditorError::Failed(status));
        }

        Ok(())
    }

    /// Editors take a column in different units, so count it from the text before the cursor.
    fn location_arguments(&self, path: &Path, line: u32, prefix: Option<&str>) -> Vec<OsString> {
        const TAB_SIZE: usize = 8;

        let words = shlex::split(&self.0).unwrap_or_default();
        if words.last().is_some_and(|word| word == "--") {
            return vec![path.into()];
        }

        let program = words.first().map(Path::new).unwrap_or_else(|| Path::new(""));
        let name = program.file_name().and_then(|name| name.to_str());
        let resolved = match name {
            Some("vi" | "view" | "nano") if prefix.is_some() => resolved_program(program),
            _ => None,
        };
        let name = match (
            name,
            resolved
                .as_deref()
                .and_then(Path::file_name)
                .and_then(|name| name.to_str()),
        ) {
            (Some("vi" | "view"), Some("vim.tiny")) => Some("vim.tiny"),
            (Some("vi" | "view"), Some(resolved)) if resolved.starts_with("vim.") => Some("vim"),
            (Some("vi" | "view"), Some("vim" | "nvim")) => Some("vim"),
            (Some("nano"), Some("pico")) => Some("pico"),
            _ => name,
        };

        let located = |column: Option<usize>| {
            let mut located = path.as_os_str().to_os_string();
            located.push(format!(":{line}"));

            if let Some(column) = column {
                located.push(format!(":{column}"));
            }

            located
        };
        let display_column = |prefix: &str| {
            prefix.chars().fold(0, |width, character| {
                width
                    + if character == '\t' {
                        TAB_SIZE - width % TAB_SIZE
                    } else {
                        character.width().unwrap_or(0)
                    }
            }) + 1
        };

        let wait_for_file = |mut arguments: Vec<OsString>| {
            if prefix.is_some() && !words.iter().any(|word| matches!(word.as_str(), "-w" | "--wait")) {
                // The temporary file must stay available until the user closes it.
                arguments.insert(0, "--wait".into());
            }

            arguments
        };

        match (name, prefix) {
            (Some("code" | "code-insiders" | "codium"), prefix) => wait_for_file(vec![
                "-g".into(),
                located(prefix.map(|text| text.encode_utf16().count() + 1)),
            ]),
            (Some("zed" | "subl"), prefix) => wait_for_file(vec![located(prefix.map(|text| text.chars().count() + 1))]),
            (Some("hx" | "helix" | "ms"), Some(text)) => vec![located(Some(text.graphemes(true).count() + 1))],
            (Some("vim.tiny"), Some(text)) => {
                // Vim Tiny can move in Normal mode but has no Vimscript functions.
                let columns = text.graphemes(true).count();
                let right = if columns > 0 {
                    format!("{columns}l")
                } else {
                    String::new()
                };

                vec![
                    format!("+setlocal virtualedit+=onemore|normal! {line}G0{right}").into(),
                    path.into(),
                ]
            }
            (Some("vim" | "nvim" | "gvim" | "mvim" | "vim.basic"), Some(text)) => {
                let column = text.len() + 1;
                // Normal mode needs `onemore` to place the cursor just after the final character.
                let mut arguments = vec![
                    format!("+setlocal virtualedit+=onemore|call cursor({line},{column})").into(),
                    path.into(),
                ];

                if matches!(name, Some("gvim" | "mvim")) || words.iter().any(|word| word == "-g") {
                    // Vim's GUI normally forks, which would let the launcher remove the temporary file too early.
                    arguments.insert(0, "-f".into());
                }

                arguments
            }
            (Some("kak"), Some(text)) => vec![format!("+{line}:{}", text.len() + 1).into(), path.into()],
            (Some("emacs"), Some(text)) => {
                vec![
                    format!("+{line}").into(),
                    path.into(),
                    "--eval".into(),
                    format!("(forward-char {})", text.chars().count()).into(),
                ]
            }
            (Some("emacsclient"), Some(text)) => {
                vec![format!("+{line}:{}", display_column(text)).into(), path.into()]
            }
            (Some("nano" | "rnano"), Some(text)) => {
                let mut arguments = vec![format!("+{line},{}", display_column(text)).into(), path.into()];

                if text.contains('\t') {
                    // Nano measures the column in screen cells using its configured tab size.
                    arguments.insert(0, format!("--tabsize={TAB_SIZE}").into());
                }

                arguments
            }
            (Some("vi" | "view" | "pico"), _) | (_, None) => vec![format!("+{line}").into(), path.into()],
            // A custom editor command may only accept a filename. Preserve that invocation for temporary files.
            (_, Some(_)) => vec![path.into()],
        }
    }
}

/// Resolves an executable alias, such as macOS's `vi` and `nano`.
fn resolved_program(program: &Path) -> Option<PathBuf> {
    if program.file_name()? != program.as_os_str() {
        return program.canonicalize().ok();
    }

    let path = env::var_os("PATH")?;

    env::split_paths(&path)
        .map(|directory| directory.join(program))
        .find(|candidate| {
            candidate
                .metadata()
                .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        })?
        .canonicalize()
        .ok()
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    let result = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(Error::Runtime)
        .and_then(|runtime| runtime.block_on(run(cli)));

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("jjb: {}", ErrorChain(&error));

            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<(), Error> {
    let directories = etcetera::choose_base_strategy()?;
    let options = Options {
        path: cli.path,
        review_range: match cli.branch {
            Some(name) => ReviewRange::Branch(name),
            None => ReviewRange::Range {
                base: cli.base.map(Into::into),
                head: cli.head.map(Into::into),
            },
        },
        jj_config: repo::Config::from_environment(),
        limits: SizeLimits::default(),
        unreviewed_at_first_start: true,
        truecolor: env::var("COLORTERM").is_ok_and(|value| matches!(value.as_str(), "truecolor" | "24bit")),
        state_dir: directories.state_dir().unwrap_or_else(|| directories.data_dir()),
        clock: Clock::System,
    };

    let log_path = options.state_dir.join("jujuba").join("jujuba.log");
    let log = open_log(&log_path).map_err(|source| Error::Log { path: log_path, source })?;
    let mode = TerminalMode::enter(log).map_err(Error::Terminal)?;
    let terminal = Terminal::new(CrosstermBackend::new(io::stdout())).map_err(Error::Terminal)?;
    let (session, shutdown) = Session::start(options, terminal);

    // The UI runs on a task of its own, so that a panic in it only unwinds that task. The store still applies the
    // review's last changes then, because dropping the session, which also happens when the task panics, tells the
    // store to close.
    let ui = tokio::spawn(event_loop(session, mode)).await;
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

/// Opens the log file at `path`, which takes what the app and its libraries write to stderr while the terminal is in
/// jujuba's mode.
///
/// The file is appended to, so that apps that run at the same time keep each other's lines, and it starts over once it
/// is larger than a mebibyte, so that it can't grow without end.
fn open_log(path: &Path) -> io::Result<File> {
    const MAX_LEN: u64 = 1 << 20;

    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory)?;
    }

    let log = File::options().create(true).append(true).open(path)?;

    if log.metadata()?.len() > MAX_LEN {
        log.set_len(0)?;
    }

    Ok(log)
}

/// Handles events and draws frames until the user quits or a signal asks the app to end.
async fn event_loop(mut session: Session<CrosstermBackend<Stdout>>, mode: TerminalMode) -> Result<(), Error> {
    /// The shortest time between two frames, so that a burst of events draws at most one frame per refresh of a
    /// 60 Hz display.
    const FRAME_INTERVAL: Duration = Duration::from_micros(16_667);

    let mut host = TerminalHost {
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

/// What the binary does for the app: the terminal in jujuba's mode and its events, the signals and the clipboard.
struct TerminalHost {
    mode: TerminalMode,

    /// The events of the terminal, dropped before another program uses the terminal and recreated after.
    events: Option<EventStream>,

    signals: Signals,
    clipboard: Clipboard,
}

impl TerminalHost {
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
        /// How long the app waits for the shell to continue it before it takes the terminal back anyway, for a process
        /// group that doesn't stop, such as one whose shell doesn't do job control, for which the kernel drops the
        /// signal.
        const CONTINUE_TIMEOUT: Duration = Duration::from_millis(100);

        let stop = async {
            // A new listener doesn't receive the signals that arrived before it, such as when the user stopped and
            // continued the editor.
            let continue_kind = SignalKind::from_raw(rustix::process::Signal::CONT.as_raw());
            let mut continued = signal(continue_kind).map_err(Error::Suspend)?;
            // The whole process group stops, as the terminal's ctrl-z stops it, so that the shell sees the job stop.
            rustix::process::kill_current_process_group(rustix::process::Signal::TSTP)
                .map_err(|error| Error::Suspend(error.into()))?;
            // The call can return before the process stops, because the kernel stops it when it delivers the signal,
            // which can be to another thread. So the terminal goes back to jujuba's mode only once the shell continued
            // the process.
            let _ = tokio::time::timeout(CONTINUE_TIMEOUT, continued.recv()).await;

            Ok(())
        };

        self.in_foreground(session, stop).await?
    }
}
