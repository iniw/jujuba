//! Puts yanked text on the clipboard: the system's, where there is one, and the terminal's, through OSC 52, where the
//! system's may not be the user's.

use std::{collections::VecDeque, env, future, io, sync::mpsc, thread};

use crossterm::{clipboard::CopyToClipboard, execute};
use jujuba_core::YankError;
use tokio::sync::oneshot;

/// The clipboards that yanked text goes to.
pub struct Clipboard {
    /// The thread that owns the system's clipboard, once the first yank started it. On X11 a clipboard only holds its
    /// text while the program that set it keeps it open, so the thread keeps it open until the app ends. Setting the
    /// text can take a round trip to the X server, which has no timeout, so the app never waits for the thread.
    system: Option<mpsc::Sender<SystemYank>>,

    /// The yanks that the thread hasn't finished, oldest first, with the receivers of their results. The thread sets
    /// the texts in order, so the oldest finishes first.
    pending: VecDeque<(String, oneshot::Receiver<Result<(), arboard::Error>>)>,

    /// Whether the app runs over SSH, where the system's clipboard is that of the remote machine rather than the
    /// user's.
    is_remote: bool,
}

impl Clipboard {
    /// The clipboards of this process, which runs over SSH when sshd set `SSH_CONNECTION` in its environment.
    pub fn new() -> Self {
        Self {
            system: None,
            pending: VecDeque::new(),
            is_remote: env::var_os("SSH_CONNECTION").is_some(),
        }
    }

    /// Starts putting `text` on the system's clipboard, and on the terminal's where the system's may not be the
    /// user's, as [`yanked`](Self::yanked) describes.
    pub fn yank(&mut self, text: String) {
        let system = self.system.get_or_insert_with(|| {
            let (sender, yanks) = mpsc::channel::<SystemYank>();
            thread::spawn(move || {
                let mut clipboard = None;
                for (text, result) in yanks {
                    // A clipboard that failed to open may open for a later yank, as when the display came back.
                    let set = match &mut clipboard {
                        Some(clipboard) => Ok(clipboard),
                        None => arboard::Clipboard::new().map(|opened| clipboard.insert(opened)),
                    }
                    .and_then(|clipboard| clipboard.set_text(text));
                    let _ = result.send(set);
                }
            });

            sender
        });
        let (result, received) = oneshot::channel();
        let _ = system.send((text.clone(), result));
        self.pending.push_back((text, received));
    }

    /// Waits until the system's clipboard took the text of the oldest yank, or failed to, and puts the text on the
    /// terminal's clipboard too when the system's failed, or over SSH. Returns an error when the system's clipboard
    /// failed, and never returns without a yank. Dropping the future before it returns keeps the yank waiting.
    ///
    /// The terminal's clipboard works over SSH, and the system's works in terminals that don't support OSC 52. On the
    /// user's own machine, the terminal puts the text of OSC 52 on the system's clipboard too, so the two would race.
    /// On macOS, a write to the pasteboard first clears it and then writes the text, and AppKit refuses the text when
    /// another program wrote in between, as the terminal does when it handles the OSC 52 right away. Whether the
    /// terminal supports OSC 52 can't be known, so the error only tells whether writing the OSC 52 sequence failed.
    pub async fn yanked(&mut self) -> Result<(), YankError> {
        let Some((_, received)) = self.pending.front_mut() else {
            return future::pending().await;
        };
        let system = received.await.unwrap_or_else(|_| {
            Err(arboard::Error::Unknown {
                description: "the thread of the clipboard stopped".to_owned(),
            })
        });
        let (text, _) = self.pending.pop_front().expect("the yank waited at the front");
        if system.is_ok() && !self.is_remote {
            return Ok(());
        }

        let terminal = execute!(io::stdout(), CopyToClipboard::to_clipboard_from(&text));

        match (system, terminal) {
            (Ok(()), _) => Ok(()),
            (Err(system), Ok(())) => Err(YankError::TerminalOnly(Box::new(system))),
            (Err(system), Err(terminal)) => Err(YankError::Failed {
                terminal,
                system: Box::new(system),
            }),
        }
    }
}

/// A text for the system's clipboard, with the sender of the result of setting it.
type SystemYank = (String, oneshot::Sender<Result<(), arboard::Error>>);
