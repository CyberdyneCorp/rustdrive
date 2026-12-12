//! The root application state: the route (section, sub-tab and modal), input in progress, the
//! notice line, the caller's capabilities, and one sub-state per screen (decisions D-4c.7 C6
//! and K1).

use crate::caps::{Capabilities, Need};
use crate::keys::Key;
use crate::nav::Route;
use crate::screens::{
    ScreenId, activity, admin, audit, browser, login, operator, palette, preview, queue, search,
    share,
};

#[derive(Debug, Clone, PartialEq, Eq)]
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
    pub login: login::State,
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
            login: login::State::default(),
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
}
