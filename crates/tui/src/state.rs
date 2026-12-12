//! The root application state: the route (section, sub-tab and modal), input in progress, the
//! notice line, the caller's capabilities, and one sub-state per screen (decisions D-4c.7 C6
//! and K1).

use std::time::Duration;

use crate::caps::{Capabilities, Need, Offer};
use crate::keys::Key;
use crate::nav::Route;
use crate::screens::{
    ScreenId, activity, admin, audit, browser, home, login, operator, palette, preview, queue,
    search, share,
};
use crate::theme::Theme;
use crate::toast::Toasts;

/// How the console draws (decisions K15 to K18): set at start from the flags, `tui.toml` and
/// the environment; `Ctrl+t` changes the theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Display {
    pub theme: Theme,
    /// No slides or moving tab track: every change appears in the next frame.
    pub reduced_motion: bool,
    /// Mouse input (`--no-mouse` turns it off).
    pub mouse: bool,
    /// OSC 8 hyperlinks (`--no-links` turns them off).
    pub links: bool,
    pub images: Images,
}

impl Default for Display {
    fn default() -> Self {
        Self {
            theme: Theme::Dark,
            reduced_motion: false,
            mouse: true,
            links: true,
            images: Images::Auto,
        }
    }
}

/// Inline images in the preview (`--images`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Images {
    Off,
    /// Half-block cells on any terminal.
    Cells,
    /// The terminal's graphics protocol when it has one, else cells.
    #[default]
    Auto,
}

/// The terminal's size in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub columns: u16,
    pub rows: u16,
}

/// Columns from which the sidebar shows.
pub const SIDEBAR_FROM: u16 = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent flags of the shell, each set by its own key or event"
)]
pub struct State {
    /// The sign-in page fills the window instead of the console.
    pub signing_in: bool,
    /// The section and sub-tab shown once signed in.
    pub route: Route,
    /// Where a sign-in lands (`--start`).
    pub start: Route,
    /// The modal open over the page, if any.
    pub modal: Option<ScreenId>,
    /// Keys of an unfinished chord, such as the first `g` of `g g`.
    pub pending: Vec<Key>,
    /// The last error or notice, shown until the next key press.
    pub notice: Option<Notice>,
    /// The caller's grants from `GET /v1/me` (C8, K8). They only decide which actions and
    /// sub-tabs are offered; the server enforces them.
    pub caps: Capabilities,
    pub quit: bool,
    /// The console's clock: time since the session started, from [`crate::Msg::Tick`].
    pub now: Duration,
    /// The terminal has focus (assumed when it does not report focus).
    pub focused: bool,
    pub size: Size,
    /// The sidebar is wanted (`Ctrl+b`); it shows only from [`SIDEBAR_FROM`] columns.
    pub sidebar: bool,
    /// The help overlay is open (`?`).
    pub help: bool,
    pub display: Display,
    pub toasts: Toasts,
    /// The last manual refresh (`Ctrl+r`), so it runs at most once a second.
    pub last_refresh: Option<Duration>,
    /// When to list the open remote folder again after changes in the feed (debounced).
    pub relist_at: Option<Duration>,
    pub login: login::State,
    pub home: home::State,
    pub browser: browser::State,
    pub queue: queue::State,
    pub activity: activity::State,
    pub preview: preview::State,
    pub share: share::State,
    pub search: search::State,
    pub palette: palette::State,
    pub audit: audit::State,
    pub admin: admin::State,
    pub operator: operator::State,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    /// Something to retry, such as an unavailable service.
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub level: Level,
    pub text: String,
}

impl State {
    /// A signed-in state showing `route`, with nothing loaded yet.
    pub fn at(route: Route) -> Self {
        Self {
            signing_in: false,
            route,
            start: route,
            modal: None,
            pending: Vec::new(),
            notice: None,
            caps: Capabilities::default(),
            quit: false,
            now: Duration::ZERO,
            focused: true,
            size: Size {
                columns: 80,
                rows: 24,
            },
            sidebar: true,
            help: false,
            display: Display::default(),
            toasts: Toasts::default(),
            last_refresh: None,
            relist_at: None,
            login: login::State::default(),
            home: home::State::default(),
            browser: browser::State::default(),
            queue: queue::State::default(),
            activity: activity::State::default(),
            preview: preview::State::default(),
            share: share::State::default(),
            search: search::State::default(),
            palette: palette::State::default(),
            audit: audit::State::default(),
            admin: admin::State::default(),
            operator: operator::State::default(),
        }
    }

    /// The sign-in page; a sign-in then shows `start`.
    pub fn signing_in(start: Route) -> Self {
        Self {
            signing_in: true,
            ..Self::at(start)
        }
    }

    /// The page filling the window: the sign-in page, or the route's sub-tab.
    pub fn page(&self) -> ScreenId {
        if self.signing_in {
            return ScreenId::Login;
        }
        self.route.screen().unwrap_or(ScreenId::Home)
    }

    /// The screen that receives input: the modal if one is open, else the page.
    pub fn active(&self) -> ScreenId {
        self.modal.unwrap_or_else(|| self.page())
    }

    pub fn holds(&self, need: Need) -> bool {
        self.caps.holds(need)
    }

    pub fn signed_in(&self) -> bool {
        !self.signing_in
    }

    /// How the page's sub-tab is offered: a page missing only the admin scope shows a locked
    /// panel instead of its screen, and loads nothing.
    pub fn page_offer(&self) -> Offer {
        if self.signing_in {
            return Offer::Shown;
        }
        let need = self
            .route
            .section
            .tabs()
            .get(self.route.tab)
            .and_then(|tab| tab.need);
        self.caps.offer(need)
    }

    /// Whether the sidebar shows now.
    pub fn sidebar_shown(&self) -> bool {
        self.sidebar && self.signed_in() && self.size.columns >= SIDEBAR_FROM
    }

    /// Whether `screen` is on screen with nothing over it and the terminal focused: when its
    /// polling may run (K7).
    pub fn visible(&self, screen: ScreenId) -> bool {
        self.focused
            && self.signed_in()
            && self.modal.is_none()
            && !self.help
            && self.page() == screen
            && self.page_offer() == Offer::Shown
    }
}
