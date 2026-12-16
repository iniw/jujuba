//! Puts the terminal in the mode that jujuba draws in, and restores it on every exit path, including panics.

use std::{
    fs::{self, File},
    io::{self, IsTerminal as _, Write as _},
    mem,
    os::fd::{AsFd as _, OwnedFd},
    path::{Path, PathBuf},
    time::Duration,
};

use crossterm::{
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
    },
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use rustix::termios::{OptionalActions, Termios};

/// The terminal in jujuba's mode: raw, on the alternate screen, with mouse capture, bracketed paste and the kitty
/// keyboard protocol where the terminal supports it. Dropping it restores the terminal.
///
/// In jujuba's mode, stderr goes to a log file, because ratatui only draws the cells that changed since the last frame
/// and assumes that the screen still shows that frame. Text from anything else, such as AppKit's log of a failed write
/// to the pasteboard or panic output from a thread, goes to the log file instead of staying on the screen or scrolling
/// rows up. Stdout stays the terminal, because jujuba draws on it, and crossterm writes its queries of the terminal,
/// such as that of the cursor position, to it.
pub struct TerminalMode {
    /// The file that stderr goes to in jujuba's mode.
    log: File,

    /// A duplicate of the stderr that the app started with, which stderr goes back to when the terminal is restored.
    stderr: OwnedFd,

    /// The controlling terminal, whose initial termios [`suspend`](Self::suspend) restores.
    tty: OwnedFd,

    /// The termios from before jujuba entered raw mode, saved once so that quitting restores it even if an external
    /// editor leaves the terminal altered.
    original_termios: Option<Termios>,

    /// Whether the terminal supports the kitty keyboard protocol, queried once on first entry.
    supports_keyboard_enhancement: Option<bool>,

    /// Whether jujuba pushed keyboard flags of the kitty protocol, which it must pop when it restores the terminal.
    keyboard_flags_pushed: bool,

    /// Whether the terminal is currently in jujuba's mode.
    active: bool,
}

impl TerminalMode {
    /// Puts the terminal in jujuba's mode, redirecting stderr to a log file at `log_path`.
    pub fn enter(log_path: &Path) -> Result<Self, Error> {
        let log = open_log(log_path).map_err(|source| Error::Log {
            path: log_path.to_owned(),
            source,
        })?;
        let tty = tty_fd()?;
        let original_termios = rustix::termios::tcgetattr(&tty).ok();
        let stderr = io::stderr().as_fd().try_clone_to_owned()?;
        let mut mode = Self {
            log,
            stderr,
            tty,
            original_termios,
            supports_keyboard_enhancement: None,
            keyboard_flags_pushed: false,
            active: false,
        };
        // When a step fails, dropping the mode undoes the steps before it.
        mode.activate()?;

        Ok(mode)
    }

    /// Restores the terminal, with stderr going to the stderr that the app started with, unless it is restored
    /// already, so that another program, such as `$EDITOR`, has it until [`resume`](Self::resume).
    pub fn suspend(&mut self) -> Result<(), Error> {
        if !mem::replace(&mut self.active, false) {
            return Ok(());
        }

        let mut first_error = rustix::stdio::dup2_stderr(&self.stderr).err().map(io::Error::from);

        let mut stdout = io::stdout();

        if mem::take(&mut self.keyboard_flags_pushed)
            && let Err(error) = execute!(stdout, PopKeyboardEnhancementFlags)
        {
            first_error.get_or_insert(error);
        }

        if let Err(error) = execute!(
            stdout,
            DisableBracketedPaste,
            DisableMouseCapture,
            LeaveAlternateScreen,
            crossterm::cursor::Show
        ) {
            first_error.get_or_insert(error);
        }

        if let Err(error) = stdout.flush() {
            first_error.get_or_insert(error);
        }

        if let Err(error) = terminal::disable_raw_mode() {
            first_error.get_or_insert(error);
        }

        if let Some(termios) = &self.original_termios
            && let Err(error) = rustix::termios::tcsetattr(&self.tty, OptionalActions::Now, termios)
        {
            first_error.get_or_insert(error.into());
        }

        match first_error {
            Some(error) => Err(error.into()),
            None => Ok(()),
        }
    }

    /// Takes the terminal back after [`suspend`](Self::suspend).
    pub fn resume(&mut self) -> Result<(), Error> {
        // Dropping an event stream wakes crossterm's reader so its thread stops polling. If the thread wasn't polling
        // yet, that wake stays pending until the next poll, where it would interrupt terminal queries such as
        // `cursor::position()` when ratatui clears the screen. Drain any buffered events first so the final
        // `event::poll(Duration::ZERO)` reaches crossterm's selector and consumes the wake.
        while event::poll(Duration::ZERO)? {
            let _ = event::read()?;
        }

        self.activate()
    }

    /// Puts the terminal in jujuba's mode, with stderr going to the log.
    fn activate(&mut self) -> Result<(), Error> {
        terminal::enable_raw_mode()?;
        self.active = true;

        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen, EnableMouseCapture, EnableBracketedPaste)?;

        // With only disambiguated escape codes, the terminal sends `%` as a plain character. A terminal that reports
        // all keys as escape codes sends it as shift-5, which the keymap can only map back to `%` if the terminal also
        // reports alternate keys. So jujuba asks for alternate keys too, in case the terminal reports more keys as
        // escape codes than jujuba asked for.
        let supports = *self
            .supports_keyboard_enhancement
            .get_or_insert_with(|| terminal::supports_keyboard_enhancement().unwrap_or(false));

        if supports {
            execute!(
                stdout,
                PushKeyboardEnhancementFlags(
                    KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                        | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
                )
            )?;
            self.keyboard_flags_pushed = true;
        }

        rustix::stdio::dup2_stderr(&self.log).map_err(io::Error::from)?;

        Ok(())
    }
}

impl Drop for TerminalMode {
    fn drop(&mut self) {
        let _ = self.suspend();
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
    Terminal(#[from] io::Error),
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

/// An owned file descriptor for the controlling terminal: a duplicate of stdin when stdin is a tty, or `/dev/tty`.
fn tty_fd() -> io::Result<OwnedFd> {
    let stdin = io::stdin();

    if stdin.is_terminal() {
        stdin.as_fd().try_clone_to_owned()
    } else {
        Ok(File::options().read(true).write(true).open("/dev/tty")?.into())
    }
}
