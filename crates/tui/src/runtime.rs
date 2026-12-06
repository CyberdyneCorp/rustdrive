//! The thin adapter between the app and Termite (decision D-4c.1): it turns terminal input into
//! [`Msg::Key`], runs [`update`], submits [`view`], and runs each [`Cmd`] on a Termite worker.
//!
//! A worker spawns the command as a task of the tokio runtime (the HTTP client needs one), waits
//! for it and posts the resulting message to an in-process queue; the loop drains the queue
//! between input polls. Termite types appear only here and in the `view` functions.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use termite::{Frame, InteractionInput, KeyPhase, KeySymbol, Modifiers, Session};
use tokio::runtime::Handle;

use crate::cmd::{self, Cmd};
use crate::keys::Key;
use crate::msg::Msg;
use crate::remote::{Remote, RemoteError};
use crate::screens::ScreenId;
use crate::state::State;
use crate::update::update;
use crate::view::{ROOT, STYLESHEET, view};

/// How often a test's [`Runtime::settle`] looks for finished commands.
const SETTLE_POLL: Duration = Duration::from_millis(5);

/// A command's outcome as posted by its worker: `None` when it produced no message.
type Outcome = Option<Msg>;

pub struct Runtime {
    session: Session,
    state: State,
    remote: Arc<dyn Remote>,
    tokio: Handle,
    outbox: Sender<Outcome>,
    inbox: Receiver<Outcome>,
    /// Commands started whose outcome has not arrived yet.
    in_flight: usize,
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runtime")
            .field("state", &self.state)
            .field("in_flight", &self.in_flight)
            .finish_non_exhaustive()
    }
}

impl Runtime {
    /// Mounts the first frame of `state` in `session` (live or headless).
    pub fn new(
        mut session: Session,
        state: State,
        remote: Arc<dyn Remote>,
        tokio: Handle,
    ) -> Result<Self> {
        session.set_stylesheet(STYLESHEET)?;
        // Copies (`Cmd::Copy`) reach the terminal's clipboard over OSC 52.
        session.set_clipboard_export(true)?;
        session.submit(view(&state))?;
        let (outbox, inbox) = channel();
        Ok(Self {
            session,
            state,
            remote,
            tokio,
            outbox,
            inbox,
            in_flight: 0,
        })
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    /// The session, for snapshots and scripted input in tests.
    pub fn session_mut(&mut self) -> &mut Session {
        &mut self.session
    }

    /// Applies one message, starts the commands it asks for and re-renders.
    pub fn dispatch(&mut self, msg: Msg) -> Result<()> {
        for cmd in update(&mut self.state, msg) {
            match cmd {
                Cmd::Copy(text) => {
                    self.session.copy_to_clipboard(text)?;
                }
                cmd => self.spawn(cmd)?,
            }
        }
        self.session.submit(view(&self.state))?;
        Ok(())
    }

    fn spawn(&mut self, cmd: Cmd) -> Result<()> {
        let remote = Arc::clone(&self.remote);
        let tokio = self.tokio.clone();
        let reply = Reply::new(self.outbox.clone(), cmd.screen());
        self.session
            .spawn_worker(ROOT, None, move |_cancellation| {
                // The command runs as a task of the runtime, not on this thread: when the app
                // quits, shutting the runtime down drops the task with its timers and sockets
                // instead of waking it into a panic. A task that dies or is dropped posts the
                // failure of `Reply`'s drop.
                let task = tokio.spawn(async move { cmd::run(cmd, remote.as_ref()).await });
                if let Ok(outcome) = tokio.block_on(task) {
                    reply.post(outcome);
                }
                Ok(0)
            })?;
        self.in_flight += 1;
        Ok(())
    }

    /// Waits up to `timeout` for input, applies it and every finished command, and draws.
    /// Returns `false` once the app wants to quit.
    pub fn step(&mut self, timeout: Duration) -> Result<bool> {
        if let Some(routed) = self.session.poll_interaction(timeout)?
            && let Some(key) = key_of(&routed.input)
        {
            self.dispatch(Msg::Key(key))?;
        }
        while self.session.poll_runtime()?.is_some() {}
        self.drain()?;
        self.session.draw()?;
        Ok(!self.state.quit)
    }

    /// Applies the messages of every command that has finished.
    fn drain(&mut self) -> Result<()> {
        while let Ok(outcome) = self.inbox.try_recv() {
            self.in_flight -= 1;
            if let Some(msg) = outcome {
                self.dispatch(msg)?;
            }
        }
        Ok(())
    }

    /// Injects `key` as a key press and processes it, as a person at the terminal would.
    /// Headless sessions only.
    pub fn press(&mut self, key: Key) -> Result<()> {
        let (key, modifiers) = symbol_of(key);
        self.session.inject_interaction(InteractionInput::Key {
            key,
            phase: KeyPhase::Press,
            modifiers,
        })?;
        self.step(Duration::ZERO)?;
        Ok(())
    }

    /// Waits until every started command, and every command those started, has been applied.
    pub fn settle(&mut self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        self.drain()?;
        while self.in_flight > 0 {
            if Instant::now() > deadline {
                bail!(
                    "{} commands still running after {timeout:?}",
                    self.in_flight
                );
            }
            std::thread::sleep(SETTLE_POLL);
            self.drain()?;
        }
        Ok(())
    }

    /// Paints the current state and returns the frame.
    pub fn draw(&mut self) -> Result<Frame> {
        Ok(self.session.draw()?)
    }

    /// The current frame's text, one line per row, without styles or trailing spaces.
    pub fn screen_text(&mut self) -> Result<String> {
        let frame = self.draw()?;
        let columns = usize::from(frame.size().columns).max(1);
        Ok(frame
            .cells()
            .chunks(columns)
            .map(|row| {
                let line: String = row.iter().map(|cell| cell.symbol.as_str()).collect();
                line.trim_end().to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n"))
    }

    /// Runs the input loop until the app quits, then restores the terminal.
    pub fn run(mut self, poll: Duration) -> Result<()> {
        while self.step(poll)? {}
        self.session.close()?;
        Ok(())
    }
}

/// Posts one command's outcome to the UI exactly once. A worker dropped before it posts (Termite
/// cancelled it, or the command panicked) posts a failure of the command's screen instead, so
/// no spinner waits forever and [`Runtime::settle`] still returns.
struct Reply {
    outbox: Sender<Outcome>,
    screen: Option<ScreenId>,
    posted: bool,
}

impl Reply {
    fn new(outbox: Sender<Outcome>, screen: Option<ScreenId>) -> Self {
        Self {
            outbox,
            screen,
            posted: false,
        }
    }

    fn post(mut self, outcome: Outcome) {
        self.send(outcome);
    }

    fn send(&mut self, outcome: Outcome) {
        self.posted = true;
        // The receiver is gone only when the UI is shutting down.
        let _ = self.outbox.send(outcome);
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        if self.posted {
            return;
        }
        let interrupted = self.screen.map(|screen| Msg::Failed {
            screen,
            error: RemoteError::Unreachable {
                message: "the request stopped before an answer arrived".into(),
            },
        });
        self.send(interrupted);
    }
}

/// The app's key for a Termite key press; releases and keys the app has no use for are `None`.
pub fn key_of(input: &InteractionInput) -> Option<Key> {
    let InteractionInput::Key {
        key,
        phase: KeyPhase::Press | KeyPhase::Repeat,
        modifiers,
    } = input
    else {
        return None;
    };
    Some(match key {
        KeySymbol::Character(c) if modifiers.control => Key::Ctrl(c.to_ascii_lowercase()),
        KeySymbol::Character(c) => Key::Char(*c),
        KeySymbol::Tab if modifiers.shift => Key::BackTab,
        other => named_key(other)?,
    })
}

fn named_key(symbol: &KeySymbol) -> Option<Key> {
    Some(match symbol {
        KeySymbol::Enter => Key::Enter,
        KeySymbol::Escape => Key::Esc,
        KeySymbol::Tab => Key::Tab,
        KeySymbol::Up => Key::Up,
        KeySymbol::Down => Key::Down,
        KeySymbol::Left => Key::Left,
        KeySymbol::Right => Key::Right,
        KeySymbol::Home => Key::Home,
        KeySymbol::End => Key::End,
        KeySymbol::PageUp => Key::PageUp,
        KeySymbol::PageDown => Key::PageDown,
        KeySymbol::Backspace => Key::Backspace,
        KeySymbol::Delete => Key::Delete,
        _ => return None,
    })
}

/// The Termite key press for one of the app's keys (the reverse of [`key_of`]).
fn symbol_of(key: Key) -> (KeySymbol, Modifiers) {
    let plain = |symbol| (symbol, Modifiers::default());
    match key {
        Key::Char(c) => plain(KeySymbol::Character(c)),
        Key::Ctrl(c) => (
            KeySymbol::Character(c),
            Modifiers {
                control: true,
                ..Modifiers::default()
            },
        ),
        Key::BackTab => (
            KeySymbol::Tab,
            Modifiers {
                shift: true,
                ..Modifiers::default()
            },
        ),
        Key::Enter => plain(KeySymbol::Enter),
        Key::Esc => plain(KeySymbol::Escape),
        Key::Tab => plain(KeySymbol::Tab),
        Key::Up => plain(KeySymbol::Up),
        Key::Down => plain(KeySymbol::Down),
        Key::Left => plain(KeySymbol::Left),
        Key::Right => plain(KeySymbol::Right),
        Key::Home => plain(KeySymbol::Home),
        Key::End => plain(KeySymbol::End),
        Key::PageUp => plain(KeySymbol::PageUp),
        Key::PageDown => plain(KeySymbol::PageDown),
        Key::Backspace => plain(KeySymbol::Backspace),
        Key::Delete => plain(KeySymbol::Delete),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEYS: [Key; 16] = [
        Key::Char('j'),
        Key::Ctrl('c'),
        Key::Enter,
        Key::Esc,
        Key::Tab,
        Key::BackTab,
        Key::Up,
        Key::Down,
        Key::Left,
        Key::Right,
        Key::Home,
        Key::End,
        Key::PageUp,
        Key::PageDown,
        Key::Backspace,
        Key::Delete,
    ];

    #[test]
    fn a_dropped_reply_posts_a_failure_of_its_screen_once() {
        let (outbox, inbox) = channel();
        drop(Reply::new(outbox.clone(), Some(ScreenId::Browser)));
        let Ok(Some(Msg::Failed { screen, error })) = inbox.try_recv() else {
            panic!("expected a failure");
        };
        assert_eq!(screen, ScreenId::Browser);
        assert!(matches!(error, RemoteError::Unreachable { .. }));

        Reply::new(outbox, Some(ScreenId::Browser)).post(None);
        assert_eq!(inbox.try_recv(), Ok(None));
        assert!(inbox.try_recv().is_err(), "posted once");
    }

    #[test]
    fn every_app_key_round_trips_through_termite_input() {
        for key in KEYS {
            let (symbol, modifiers) = symbol_of(key);
            let input = InteractionInput::Key {
                key: symbol,
                phase: KeyPhase::Press,
                modifiers,
            };
            assert_eq!(key_of(&input), Some(key));
        }
    }

    #[test]
    fn releases_and_other_input_are_ignored() {
        let release = InteractionInput::Key {
            key: KeySymbol::Character('j'),
            phase: KeyPhase::Release,
            modifiers: Modifiers::default(),
        };
        assert_eq!(key_of(&release), None);
        assert_eq!(key_of(&InteractionInput::Paste { text: "x".into() }), None);
        let f1 = InteractionInput::Key {
            key: KeySymbol::Function(1),
            phase: KeyPhase::Press,
            modifiers: Modifiers::default(),
        };
        assert_eq!(key_of(&f1), None);
    }
}
