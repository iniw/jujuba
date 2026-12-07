//! Puts the terminal in the mode that jujuba draws in, and restores it on every exit path, including panics.

use std::{
    fs::File,
    io::{self, Write as _},
    mem,
    os::fd::{AsFd as _, OwnedFd},
    panic,
    sync::{
        Mutex, Once, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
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

/// The terminal in jujuba's mode: raw, on the alternate screen, with mouse capture, bracketed paste and the kitty
/// keyboard protocol where the terminal supports it. Dropping it restores the terminal.
///
/// In jujuba's mode, stderr goes to a log file, because ratatui only draws the cells that changed since the last frame
/// and assumes that the screen still shows that frame. Text from anything else, such as AppKit's log of a failed write
/// to the pasteboard, would stay on the screen, and a line break on the last row would scroll every row of the frame
/// up. Stdout stays the terminal, because jujuba draws on it, and crossterm writes its queries of the terminal, such
/// as that of the cursor position, to it.
pub struct TerminalMode {
    /// The file that stderr goes to in jujuba's mode.
    log: File,

    /// A duplicate of the stderr that the app started with, which stderr goes back to when the terminal is restored.
    stderr: OwnedFd,

    /// Whether jujuba pushed keyboard flags of the kitty protocol, which it must pop when it restores the terminal.
    keyboard_flags_pushed: bool,
}

impl TerminalMode {
    /// Puts the terminal in jujuba's mode, with stderr going to `log`. Until the terminal is restored, the messages of
    /// panics are kept rather than printed, because a worker's panic that the app catches would garble the screen.
    /// [`take_panics`] returns them.
    pub fn enter(log: File) -> io::Result<Self> {
        /// The most messages of panics that the app keeps, so that a worker that panics on every file can't fill the
        /// memory. The app keeps the first ones, because they say what went wrong first.
        const MAX_PANICS: usize = 10;

        static HOOK: Once = Once::new();
        HOOK.call_once(|| {
            let previous = panic::take_hook();
            panic::set_hook(Box::new(move |info| {
                if ACTIVE.load(Ordering::SeqCst) {
                    let thread = std::thread::current();
                    let message = format!("thread '{}' {info}", thread.name().unwrap_or("<unnamed>"));
                    let mut panics = PANICS.lock().unwrap_or_else(PoisonError::into_inner);
                    if panics.len() < MAX_PANICS {
                        panics.push(message);
                    }
                } else {
                    previous(info);
                }
            }));
        });

        let mut mode = Self {
            log,
            stderr: io::stderr().as_fd().try_clone_to_owned()?,
            keyboard_flags_pushed: false,
        };
        // When a step fails, dropping the mode undoes the steps before it.
        mode.activate()?;

        Ok(mode)
    }

    /// Restores the terminal, with stderr going to the stderr that the app started with, unless it is restored
    /// already, so that another program, such as `$EDITOR`, has it until [`resume`](Self::resume).
    pub fn suspend(&mut self) -> io::Result<()> {
        if !ACTIVE.swap(false, Ordering::SeqCst) {
            return Ok(());
        }

        rustix::stdio::dup2_stderr(&self.stderr)?;

        let mut stdout = io::stdout();
        if mem::take(&mut self.keyboard_flags_pushed) {
            execute!(stdout, PopKeyboardEnhancementFlags)?;
        }
        execute!(
            stdout,
            DisableBracketedPaste,
            DisableMouseCapture,
            LeaveAlternateScreen,
            crossterm::cursor::Show
        )?;
        stdout.flush()?;

        terminal::disable_raw_mode()
    }

    /// Takes the terminal back after [`suspend`](Self::suspend).
    pub fn resume(&mut self) -> io::Result<()> {
        // Dropping an event stream wakes crossterm's reader of the terminal's input, so that the stream's thread stops
        // polling it. When no thread polls it, the wake waits for the next poll, which then ends without an event. The
        // queries of the terminal, such as that of the keyboard protocol below and that of the cursor position when
        // ratatui clears the screen, would take that for a terminal that doesn't answer, so this poll takes the wake.
        event::poll(Duration::ZERO)?;

        self.activate()
    }

    /// Puts the terminal in jujuba's mode, with stderr going to the log.
    fn activate(&mut self) -> io::Result<()> {
        terminal::enable_raw_mode()?;
        ACTIVE.store(true, Ordering::SeqCst);

        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen, EnableMouseCapture, EnableBracketedPaste)?;

        // With only disambiguated escape codes, the terminal sends `%` as a plain character. A terminal that reports
        // all keys as escape codes sends it as shift-5, which the keymap can only map back to `%` if the terminal also
        // reports alternate keys. So jujuba asks for alternate keys too, in case the terminal reports more keys as
        // escape codes than jujuba asked for.
        if terminal::supports_keyboard_enhancement().unwrap_or(false) {
            execute!(
                stdout,
                PushKeyboardEnhancementFlags(
                    KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                        | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
                )
            )?;
            self.keyboard_flags_pushed = true;
        }

        rustix::stdio::dup2_stderr(&self.log)?;

        Ok(())
    }
}

impl Drop for TerminalMode {
    fn drop(&mut self) {
        let _ = self.suspend();
    }
}

/// The messages of the panics that happened while the terminal was in jujuba's mode.
pub fn take_panics() -> Vec<String> {
    std::mem::take(&mut PANICS.lock().unwrap_or_else(PoisonError::into_inner))
}

/// Whether the terminal is in jujuba's mode, which the panic hook reads.
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// The messages of the panics that happened while the terminal was in jujuba's mode, which would garble the screen if
/// they were printed then.
static PANICS: Mutex<Vec<String>> = Mutex::new(Vec::new());
