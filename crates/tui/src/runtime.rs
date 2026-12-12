//! The thin adapter between the app and Termite (decision D-4c.1): it turns terminal input into
//! messages, runs [`update`], submits [`view`], and runs each [`Cmd`] on a Termite worker.
//!
//! A worker spawns the command as a task of the tokio runtime (the HTTP client needs one), waits
//! for it and posts the resulting message to an in-process queue; the loop drains the queue
//! between input polls. Termite types appear only here and in the `view` functions.
//!
//! The runtime also owns what needs the terminal (decisions K4, K15 to K17):
//!
//! - the clock: a Termite timer posts [`Msg::Tick`] with the session's elapsed time, every
//!   [`IDLE_TICK`], or every [`ANIMATION_TICK`] while a transition runs; a tick that changes
//!   nothing submits nothing;
//! - mouse clicks (mapped to actions by [`crate::view::clicked`]), the wheel, focus and resizes;
//! - the theme's stylesheet and palette, reduced motion, hyperlinks and `NO_COLOR`;
//! - the page's slide on a section or sub-tab switch, and the tab strip's active section;
//! - saving the theme to `tui.toml`.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use termite::{
    ColorPolicy, Easing, Frame, InteractionInput, KeyPhase, KeySymbol, Modifiers, Motion,
    MotionTiming, MotionValue, NoColorPreference, PointerButton, PointerKind, RoutedInput, Session,
};
use tokio::runtime::Handle;

use crate::cmd::{self, Cmd};
use crate::keys::{Action, Key};
use crate::msg::Msg;
use crate::remote::{Remote, RemoteError};
use crate::screens::ScreenId;
use crate::settings::Settings;
use crate::state::{Display, State};
use crate::theme::{self, Theme};
use crate::update::update;
use crate::view::{self, ROOT, SECTIONS, SLIDE_TRANSITION, view};

/// How often a test's [`Runtime::settle`] looks for finished commands.
const SETTLE_POLL: Duration = Duration::from_millis(5);
/// The clock's beat while nothing moves.
pub const IDLE_TICK: Duration = Duration::from_millis(250);
/// The clock's beat while a transition runs (about 30 frames a second).
pub const ANIMATION_TICK: Duration = Duration::from_millis(33);
/// The timer's action id.
const TICK: u64 = 1;

/// A command's outcome as posted by its worker: `None` when it produced no message.
type Outcome = Option<Msg>;
/// An outcome, and whether its command ran in the background (a polling chain that never
/// ends, which [`Runtime::settle`] does not wait for).
type Posted = (bool, Outcome);

pub struct Runtime {
    session: Session,
    state: State,
    remote: Arc<dyn Remote>,
    tokio: Handle,
    outbox: Sender<Posted>,
    inbox: Receiver<Posted>,
    /// Commands started whose outcome has not arrived yet, background ones apart.
    in_flight: usize,
    /// The display the session was last set up for.
    applied: Option<Display>,
    /// Where `Ctrl+t` saves the theme; `None` saves nothing (tests, `--demo`).
    settings: Option<PathBuf>,
    /// The clock's time until which transitions run.
    animating_until: Duration,
    /// Transitions run on the session's clock, which a headless session moves only when told:
    /// off by default so tests see each change at once, on for the terminal
    /// ([`Runtime::with_animations`]).
    animations: bool,
    /// Views submitted, so tests can tell that an idle console redraws nothing.
    submits: u64,
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runtime")
            .field("state", &self.state)
            .field("in_flight", &self.in_flight)
            .finish_non_exhaustive()
    }
}

/// Whether a command is a polling chain that runs for the whole session.
fn background(cmd: &Cmd) -> bool {
    matches!(cmd, Cmd::Activity(_))
}

impl Runtime {
    /// Mounts the first frame of `state` in `session` (live or headless) and starts the clock.
    pub fn new(
        mut session: Session,
        state: State,
        remote: Arc<dyn Remote>,
        tokio: Handle,
    ) -> Result<Self> {
        for theme in Theme::ALL {
            let (name, palette) = theme::termite_palette(theme);
            session.register_theme(name, palette)?;
        }
        session.set_color_policy(ColorPolicy {
            no_color: NoColorPreference::Environment,
            ..ColorPolicy::default()
        })?;
        // Copies (`Cmd::Copy`) reach the terminal's clipboard over OSC 52.
        session.set_clipboard_export(true)?;
        let (outbox, inbox) = channel();
        let mut runtime = Self {
            session,
            state,
            remote,
            tokio,
            outbox,
            inbox,
            in_flight: 0,
            applied: None,
            settings: None,
            animating_until: Duration::ZERO,
            animations: false,
            submits: 0,
        };
        runtime.apply_display()?;
        runtime.submit()?;
        // The views lay out for the terminal's size, known once a frame is drawn.
        let size = runtime.session.draw()?.size();
        runtime.state.size = crate::state::Size {
            columns: size.columns,
            rows: size.rows,
        };
        runtime.submit()?;
        runtime.schedule_tick()?;
        Ok(runtime)
    }

    /// Runs transitions (the page's slide, the tab track) unless motion is reduced.
    pub fn with_animations(mut self, animations: bool) -> Result<Self> {
        self.animations = animations;
        self.applied = None;
        self.apply_display()?;
        Ok(self)
    }

    /// Saves `Ctrl+t`'s theme to `path` (`tui.toml`).
    #[must_use]
    pub fn with_settings(mut self, path: Option<PathBuf>) -> Self {
        self.settings = path;
        self
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    /// The session, for snapshots and scripted input in tests.
    pub fn session_mut(&mut self) -> &mut Session {
        &mut self.session
    }

    /// Applies one message, starts the commands it asks for and re-renders. A tick that
    /// changes nothing and asks for nothing re-renders nothing.
    pub fn dispatch(&mut self, msg: Msg) -> Result<()> {
        let tick = matches!(msg, Msg::Tick(_));
        let before = tick.then(|| self.state.clone());
        let route = (self.state.signed_in(), self.state.route, self.state.modal);
        let cmds = update(&mut self.state, msg);
        let idle = before.is_some_and(|mut before| {
            // The clock itself is not a change to show.
            before.now = self.state.now;
            before.home.now = self.state.home.now;
            before.operator.align_clock(&self.state.operator);
            before == self.state
        });
        if idle && cmds.is_empty() {
            return Ok(());
        }
        for cmd in cmds {
            match cmd {
                Cmd::Copy(text) => {
                    self.session.copy_to_clipboard(text)?;
                }
                Cmd::SaveTheme(theme) => self.save_theme(theme),
                cmd => self.spawn(cmd)?,
            }
        }
        self.apply_display()?;
        let moved = route != (self.state.signed_in(), self.state.route, self.state.modal);
        if moved && self.state.signed_in() {
            self.slide()?;
        }
        self.submit()
    }

    /// How many views have been submitted.
    pub fn submits(&self) -> u64 {
        self.submits
    }

    fn submit(&mut self) -> Result<()> {
        self.submits += 1;
        self.session.submit(view(&self.state))?;
        if self.state.signed_in() {
            let pane = view::section_pane(self.state.route.section);
            if self.session.active_pane(SECTIONS)? != Some(pane) {
                self.session.set_active_pane(SECTIONS, Some(pane))?;
            }
        }
        Ok(())
    }

    /// Sets the session up for the state's theme, motion and links when they changed.
    fn apply_display(&mut self) -> Result<()> {
        let display = self.state.display;
        if self.applied == Some(display) {
            return Ok(());
        }
        let (name, _) = theme::termite_palette(display.theme);
        self.session.switch_theme(name)?;
        self.session
            .set_stylesheet(&theme::stylesheet(display.theme))?;
        self.session
            .set_reduced_motion(display.reduced_motion || !self.animations)?;
        self.session.set_hyperlinks(display.links)?;
        self.applied = Some(display);
        Ok(())
    }

    /// Slides the page in from the right; nothing moves with reduced motion.
    fn slide(&mut self) -> Result<()> {
        if self.state.display.reduced_motion || !self.animations {
            return Ok(());
        }
        self.session.start_transition(
            SLIDE_TRANSITION,
            Motion {
                from: MotionValue::Number(crate::motion::SLIDE_CELLS),
                to: MotionValue::Number(0),
                timing: MotionTiming::Duration(crate::motion::SLIDE),
                delay: Duration::ZERO,
                easing: Easing::EaseOut,
            },
        )?;
        self.animating_until = self.state.now + crate::motion::LONGEST;
        Ok(())
    }

    fn save_theme(&self, theme: Theme) {
        if let Some(path) = &self.settings {
            // The theme still changes for this run when the file cannot be written.
            let _ = Settings::save_theme(path, theme);
        }
    }

    /// Schedules the next tick: soon while a transition runs, else at the idle beat.
    fn schedule_tick(&mut self) -> Result<()> {
        let delay = if self.state.now < self.animating_until {
            ANIMATION_TICK
        } else {
            IDLE_TICK
        };
        self.session.schedule_timer(ROOT, delay, None, TICK)?;
        Ok(())
    }

    fn spawn(&mut self, cmd: Cmd) -> Result<()> {
        let remote = Arc::clone(&self.remote);
        let tokio = self.tokio.clone();
        let background = background(&cmd);
        let reply = Reply::new(self.outbox.clone(), cmd.screen(), background);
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
        if !background {
            self.in_flight += 1;
        }
        Ok(())
    }

    /// Waits up to `timeout` for input, applies it, the clock and every finished command, and
    /// draws. Returns `false` once the app wants to quit.
    pub fn step(&mut self, timeout: Duration) -> Result<bool> {
        if let Some(routed) = self.session.poll_interaction(timeout)? {
            self.input(&routed)?;
        }
        while let Some((event, tick)) = self.session.poll_runtime_with_timer_tick()? {
            if let (termite::RuntimeEvent::Timer { action: TICK, .. }, Some(tick)) = (event, tick) {
                self.dispatch(Msg::Tick(tick.observed))?;
                self.schedule_tick()?;
            }
        }
        self.drain()?;
        self.session.draw()?;
        Ok(!self.state.quit)
    }

    /// Turns one routed input into messages.
    fn input(&mut self, routed: &RoutedInput) -> Result<()> {
        match &routed.input {
            InteractionInput::Pointer { pointer, .. } => self.pointer(*pointer, routed.target),
            InteractionInput::TerminalFocus { focused } => self.dispatch(Msg::Focus(*focused)),
            InteractionInput::Resize { columns, rows } => self.dispatch(Msg::Resized {
                columns: *columns,
                rows: *rows,
            }),
            input => match key_of(input) {
                Some(key) => self.dispatch(Msg::Key(key)),
                None => Ok(()),
            },
        }
    }

    /// A click opens what it hits: a section tab (Termite switched the strip), a sidebar
    /// entry, a sub-tab or an alert. The wheel moves the selection.
    fn pointer(&mut self, pointer: PointerKind, target: Option<u64>) -> Result<()> {
        if !self.state.display.mouse {
            return Ok(());
        }
        match pointer {
            PointerKind::Wheel { y, .. } if y != 0 => {
                let action = if y > 0 { Action::Down } else { Action::Up };
                self.dispatch(Msg::Action(action))
            }
            PointerKind::Up(PointerButton::Left) => {
                let tab = self.session.active_pane(SECTIONS).ok().flatten();
                let section = tab.and_then(view::section_of_pane);
                if self.state.signed_in()
                    && let Some(section) = section
                    && section != self.state.route.section
                {
                    return self.dispatch(Msg::Action(Action::Section(section)));
                }
                match target.and_then(|key| view::clicked(&self.state, key)) {
                    Some(action) => self.dispatch(Msg::Action(action)),
                    None => Ok(()),
                }
            }
            _ => Ok(()),
        }
    }

    /// Applies the messages of every command that has finished.
    fn drain(&mut self) -> Result<()> {
        while let Ok((background, outcome)) = self.inbox.try_recv() {
            if !background {
                self.in_flight -= 1;
            }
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

    /// Clicks the cell at `column`, `row` with the left button. Headless sessions only.
    pub fn click(&mut self, column: u16, row: u16) -> Result<()> {
        for pointer in [
            PointerKind::Down(PointerButton::Left),
            PointerKind::Up(PointerButton::Left),
        ] {
            self.session.inject_interaction(InteractionInput::Pointer {
                column,
                row,
                pointer,
                modifiers: Modifiers::default(),
            })?;
            self.step(Duration::ZERO)?;
        }
        Ok(())
    }

    /// Moves the session's clock on by `elapsed` and processes the ticks that fall due.
    /// Headless sessions only.
    pub fn advance(&mut self, elapsed: Duration) -> Result<()> {
        let mut left = elapsed;
        while !left.is_zero() {
            let step = left.min(ANIMATION_TICK);
            self.session.advance_clock(step)?;
            self.step(Duration::ZERO)?;
            left -= step;
        }
        Ok(())
    }

    /// Waits until every started command, and every command those started, has been applied.
    /// Background polling chains are not waited for.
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
    outbox: Sender<Posted>,
    screen: Option<ScreenId>,
    background: bool,
    posted: bool,
}

impl Reply {
    fn new(outbox: Sender<Posted>, screen: Option<ScreenId>, background: bool) -> Self {
        Self {
            outbox,
            screen,
            background,
            posted: false,
        }
    }

    fn post(mut self, outcome: Outcome) {
        self.send(outcome);
    }

    fn send(&mut self, outcome: Outcome) {
        self.posted = true;
        // The receiver is gone only when the UI is shutting down.
        let _ = self.outbox.send((self.background, outcome));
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
        drop(Reply::new(outbox.clone(), Some(ScreenId::Browser), false));
        let Ok((false, Some(Msg::Failed { screen, error }))) = inbox.try_recv() else {
            panic!("expected a failure");
        };
        assert_eq!(screen, ScreenId::Browser);
        assert!(matches!(error, RemoteError::Unreachable { .. }));

        Reply::new(outbox, Some(ScreenId::Browser), true).post(None);
        assert_eq!(inbox.try_recv(), Ok((true, None)));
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
