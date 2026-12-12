//! Starting the TUI: the tokio runtime for remote calls, a live Termite session, the first
//! messages, and the input loop.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use clap::{Args, ValueEnum};
use termite::{InputModes, Session};

use crate::keys::Action;
use crate::msg::Msg;
use crate::nav::{Route, Section};
use crate::remote::Remote;
use crate::remote::fake::FakeRemote;
use crate::remote::http::{HttpConfig, HttpRemote};
use crate::runtime::Runtime;
use crate::screens::{browser, home, login, queue};
use crate::settings::{self, Settings};
use crate::state::{Display, Images, State};
use crate::theme::Theme;

/// How long the loop waits for input before it applies finished commands anyway.
const POLL: Duration = Duration::from_millis(50);

/// Threads that drive remote calls; the UI itself runs on the caller's thread.
const IO_THREADS: usize = 2;

/// The arguments of `rustdrive tui`. They live here, not in the binary, so the TUI can grow
/// options without touching the shared `main.rs`. The server and organization come from the
/// client options every client command shares (`--server`, `--org`).
#[derive(Debug, Clone, Default, Args)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent command-line switches"
)]
pub struct TuiArgs {
    /// Browse a built-in sample drive instead of a server.
    #[arg(long)]
    pub demo: bool,
    /// Where the console opens after sign-in.
    #[arg(long, value_enum, default_value_t)]
    pub start: StartAt,
    /// The color theme; `auto` follows `tui.toml`, then the terminal's background
    /// (`COLORFGBG`). `Ctrl+t` cycles and saves it.
    #[arg(long, value_enum, default_value_t)]
    pub theme: ThemeChoice,
    /// No animations: every change appears in the next frame. Also `reduced_motion = true` in
    /// `tui.toml`, or `RUSTDRIVE_REDUCED_MOTION=1`.
    #[arg(long)]
    pub reduced_motion: bool,
    /// Ignore the mouse (keys only).
    #[arg(long)]
    pub no_mouse: bool,
    /// Print links as plain text instead of OSC 8 hyperlinks.
    #[arg(long)]
    pub no_links: bool,
    /// Inline images in the preview: `off`, `cells` (half blocks, any terminal) or `auto`.
    #[arg(long, value_enum, default_value_t)]
    pub images: ImagesChoice,
    /// Sign in asking for the `rustdrive:admin` scope (the Admin and Operator sections need it)
    /// when there is no stored session or its token lacks the scope; the same as `Shift+L` on
    /// the sign-in page.
    #[arg(long)]
    pub admin: bool,
}

/// `--theme`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum ThemeChoice {
    #[default]
    Auto,
    Dark,
    Light,
    HighContrast,
}

/// `--images`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum ImagesChoice {
    Off,
    Cells,
    #[default]
    Auto,
}

impl TuiArgs {
    /// How the console draws, from these flags, the saved settings and the environment `env`.
    pub fn display(&self, saved: Settings, env: impl Fn(&str) -> Option<String>) -> Display {
        let theme = match self.theme {
            ThemeChoice::Dark => Theme::Dark,
            ThemeChoice::Light => Theme::Light,
            ThemeChoice::HighContrast => Theme::HighContrast,
            ThemeChoice::Auto => saved
                .theme
                .or_else(|| Theme::from_colorfgbg(env("COLORFGBG").as_deref()))
                .unwrap_or_default(),
        };
        Display {
            theme,
            reduced_motion: crate::motion::reduced(self.reduced_motion, saved.reduced_motion, &env),
            mouse: !self.no_mouse,
            // OSC 8 links are off with `--no-links` or on a dumb terminal (K17).
            links: !self.no_links && env("TERM").as_deref() != Some("dumb"),
            images: match self.images {
                ImagesChoice::Off => Images::Off,
                ImagesChoice::Cells => Images::Cells,
                ImagesChoice::Auto => Images::Auto,
            },
        }
    }
}

/// Where the console opens (`--start`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum StartAt {
    /// The Home dashboard.
    #[default]
    Home,
    /// The browser, on the personal drive.
    Files,
}

impl StartAt {
    pub fn route(self) -> Route {
        Route::new(match self {
            Self::Home => Section::Home,
            Self::Files => Section::Files,
        })
    }
}

/// The state a run starts in and the messages that get it going.
pub type Start = (State, Vec<Msg>);

/// `rustdrive tui`: on `server` with the session `rustdrive login` stored, else on the login
/// page with an in-UI device flow. Fails before touching the terminal when there is no server
/// to talk to.
pub fn launch(args: &TuiArgs, server: Option<&str>, org: Option<&str>) -> Result<()> {
    let env = |name: &str| std::env::var(name).ok();
    let settings_path = settings::path(env);
    let saved = settings_path
        .as_deref()
        .map(Settings::load)
        .unwrap_or_default();
    let display = args.display(saved, env);
    if args.demo {
        // The demo grants every permission and installation permission (K6).
        let fake = FakeRemote::demo();
        fake.grant_everything();
        let (mut state, start) = demo(args.start);
        state.display = display;
        return run(Arc::new(fake), (state, start), None);
    }
    let server = server.ok_or_else(|| {
        anyhow!(
            "no server: pass --server URL or set RUSTDRIVE_SERVER (or try `rustdrive tui --demo`)"
        )
    })?;
    let config = HttpConfig::standard(server, org.map(str::to_owned))?;
    let remote = HttpRemote::new(config).with_context(|| format!("cannot use {server}"))?;
    // With a stored session, `--admin` signs in again only if its token lacks the admin
    // scope, which `GET /v1/me` tells (K22; see `update::signed_in`).
    let (mut state, start) = if remote.signed_in() {
        signed_in(args.start)
    } else {
        signed_out(args.start)
    };
    state.display = display;
    state.login.admin = args.admin;
    run(Arc::new(remote), (state, start), settings_path)
}

/// A start with a stored session: the console at `start`, the personal drive, the caller's
/// capabilities (`GET /v1/me`) and the transfers a previous run left unfinished.
pub fn signed_in(start: StartAt) -> Start {
    (
        State::at(start.route()),
        vec![
            Msg::Browser(browser::Msg::Start),
            Msg::Login(login::Msg::Identify),
            Msg::Queue(queue::Msg::Start),
            // The start page is shown: Home starts counting the feed.
            Msg::Action(Action::Section(start.route().section)),
        ],
    )
}

/// The `--demo` start: [`signed_in`], with Home's charts holding a few minutes of transfers and
/// an hour of activity from before the console started ([`home::demo::seed`]).
pub fn demo(start: StartAt) -> Start {
    let (mut state, msgs) = signed_in(start);
    home::demo::seed(&mut state.home);
    (state, msgs)
}

/// A start without a session: the login page, already asking for a device code; a sign-in
/// then opens `start`.
pub fn signed_out(start: StartAt) -> Start {
    (
        State::signing_in(start.route()),
        vec![Msg::Login(login::Msg::Start)],
    )
}

/// Runs the TUI in the terminal against `remote` until the user quits; `Ctrl+t` saves the
/// theme to `settings`.
pub fn run(
    remote: Arc<dyn Remote>,
    (state, start): Start,
    settings: Option<std::path::PathBuf>,
) -> Result<()> {
    let tokio = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(IO_THREADS)
        .enable_all()
        .build()?;
    let modes = InputModes {
        mouse: state.display.mouse,
        paste: true,
        focus: true,
        key_phases: false,
    };
    let session = Session::live_with_input(termite::Theme::default(), modes)?;
    let mut runtime = Runtime::new(session, state, remote, tokio.handle().clone())?
        .with_settings(settings)
        .with_animations(true)?;
    for msg in start {
        runtime.dispatch(msg)?;
    }
    runtime.run(POLL)
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    use crate::screens::ScreenId;

    #[derive(Debug, Parser)]
    struct Command {
        #[command(flatten)]
        tui: TuiArgs,
    }

    fn parse(args: &[&str]) -> TuiArgs {
        let line = std::iter::once("tui").chain(args.iter().copied());
        Command::try_parse_from(line).expect("valid arguments").tui
    }

    #[test]
    fn without_a_server_it_explains_instead_of_opening_the_terminal() {
        let err = launch(&TuiArgs::default(), None, None).expect_err("no server");
        let text = err.to_string();
        assert!(
            text.contains("--server") && text.contains("RUSTDRIVE_SERVER"),
            "{text}"
        );
        assert!(text.contains("rustdrive tui --demo"), "{text}");
    }

    #[test]
    fn the_console_opens_on_home_unless_started_in_files() {
        assert_eq!(parse(&[]).start, StartAt::Home);
        assert_eq!(parse(&["--start", "files"]).start, StartAt::Files);
        assert!(Command::try_parse_from(["tui", "--start", "admin"]).is_err());
        assert_eq!(signed_in(StartAt::Home).0.page(), ScreenId::Home);
        assert_eq!(signed_in(StartAt::Files).0.page(), ScreenId::Browser);
    }

    #[test]
    fn a_signed_in_start_loads_the_drive_the_caller_and_the_saved_queue() {
        let (state, start) = signed_in(StartAt::Files);
        assert_eq!(state.page(), ScreenId::Browser);
        assert_eq!(
            start,
            [
                Msg::Browser(browser::Msg::Start),
                Msg::Login(login::Msg::Identify),
                Msg::Queue(queue::Msg::Start),
                Msg::Action(Action::Section(Section::Files)),
            ]
        );
    }

    #[test]
    fn the_console_options_parse() {
        let args = parse(&[
            "--theme",
            "high-contrast",
            "--reduced-motion",
            "--no-mouse",
            "--no-links",
            "--images",
            "cells",
            "--admin",
        ]);
        let display = args.display(Settings::default(), |_| None);
        assert_eq!(display.theme, Theme::HighContrast);
        assert!(display.reduced_motion && !display.mouse && !display.links);
        assert_eq!(display.images, Images::Cells);
        assert!(args.admin);
        assert!(Command::try_parse_from(["tui", "--images", "sixel"]).is_err());
    }

    #[test]
    fn links_are_off_with_the_flag_or_on_a_dumb_terminal() {
        let term = |value: &'static str| move |name: &str| (name == "TERM").then(|| value.into());
        let plain = parse(&[]);
        assert!(
            plain
                .display(Settings::default(), term("xterm-256color"))
                .links
        );
        assert!(!plain.display(Settings::default(), term("dumb")).links);
        let no_links = parse(&["--no-links"]);
        assert!(
            !no_links
                .display(Settings::default(), term("xterm-256color"))
                .links
        );
    }

    #[test]
    fn auto_follows_the_saved_theme_then_the_terminal_background() {
        let args = parse(&[]);
        let light_terminal = |name: &str| (name == "COLORFGBG").then(|| "0;15".to_owned());
        assert_eq!(
            args.display(Settings::default(), light_terminal).theme,
            Theme::Light
        );
        let saved = Settings {
            theme: Some(Theme::HighContrast),
            reduced_motion: Some(true),
        };
        let display = args.display(saved, light_terminal);
        assert_eq!(display.theme, Theme::HighContrast);
        assert!(display.reduced_motion);
        assert_eq!(
            args.display(Settings::default(), |_| None).theme,
            Theme::Dark
        );
        let dark = parse(&["--theme", "dark"]).display(saved, light_terminal);
        assert_eq!(dark.theme, Theme::Dark, "the flag wins");
    }

    #[test]
    fn a_signed_out_start_asks_for_a_device_code() {
        let (state, start) = signed_out(StartAt::Files);
        assert_eq!(state.page(), ScreenId::Login);
        assert_eq!(state.start.screen(), Some(ScreenId::Browser));
        assert_eq!(start, [Msg::Login(login::Msg::Start)]);
    }
}
