//! Listens for Unix termination signals and handles `SIGTSTP`/`SIGCONT` job-control suspension.

use std::{io, time::Duration};

use tokio::signal::unix::{Signal, SignalKind, signal};

/// The signals that end the app as quitting does: those of `kill`, of a closed terminal, and the interrupt and quit
/// signals, which reach the app only while another program has the terminal or from another terminal, since raw mode
/// turns the keys into key events.
pub struct Signals {
    terminate: Signal,
    hang_up: Signal,
    interrupt: Signal,
    quit: Signal,
}

impl Signals {
    pub fn listen() -> io::Result<Self> {
        Ok(Self {
            terminate: signal(SignalKind::terminate())?,
            hang_up: signal(SignalKind::hangup())?,
            interrupt: signal(SignalKind::interrupt())?,
            quit: signal(SignalKind::quit())?,
        })
    }

    /// Waits for the next signal.
    pub async fn recv(&mut self) {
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
    pub fn forget_interrupts(&mut self) -> io::Result<()> {
        self.interrupt = signal(SignalKind::interrupt())?;
        self.quit = signal(SignalKind::quit())?;

        Ok(())
    }
}

/// Stops the current process group with `SIGTSTP` and waits until the shell continues it with `SIGCONT`.
pub async fn suspend() -> io::Result<()> {
    /// How long the app waits for the shell to continue it before it takes the terminal back anyway, for a process
    /// group that doesn't stop, such as one whose shell doesn't do job control, for which the kernel drops the signal.
    const CONTINUE_TIMEOUT: Duration = Duration::from_millis(100);

    // A new listener doesn't receive the signals that arrived before it, such as when the user stopped and continued
    // the editor.
    let continue_kind = SignalKind::from_raw(rustix::process::Signal::CONT.as_raw());
    let mut continued = signal(continue_kind)?;

    // The whole process group stops, as the terminal's ctrl-z stops it, so that the shell sees the job stop.
    rustix::process::kill_current_process_group(rustix::process::Signal::TSTP)?;

    // The call can return before the process stops, because the kernel stops it when it delivers the signal, which can
    // be to another thread. So the terminal goes back to jujuba's mode only once the shell continued the process.
    let _ = tokio::time::timeout(CONTINUE_TIMEOUT, continued.recv()).await;

    Ok(())
}
