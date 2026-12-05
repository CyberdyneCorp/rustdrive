//! The root application state: the route (page and modal), input in progress, the notice line,
//! the caller's permissions, and one sub-state per screen (decision D-4c.7 C6).

use std::collections::BTreeSet;

use crate::keys::Key;
use crate::screens::{
    ScreenId, activity, audit, browser, login, palette, preview, queue, search, share,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    /// The page filling the window: login, browser, queue or activity.
    pub page: ScreenId,
    /// The modal open over the page, if any.
    pub modal: Option<ScreenId>,
    /// Keys of an unfinished chord, such as the first `g` of `g g`.
    pub pending: Vec<Key>,
    /// The last error or notice, shown until the next key press.
    pub notice: Option<Notice>,
    /// The caller's permissions from `GET /v1/me` (C8). They only decide which actions are
    /// offered; the server enforces them.
    pub permissions: BTreeSet<String>,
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
    /// A state showing `page` with nothing loaded yet.
    pub fn new(page: ScreenId) -> Self {
        Self {
            page,
            modal: None,
            pending: Vec::new(),
            notice: None,
            permissions: BTreeSet::new(),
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
        }
    }

    /// The screen that receives input: the modal if one is open, else the page.
    pub fn active(&self) -> ScreenId {
        self.modal.unwrap_or(self.page)
    }

    pub fn permits(&self, permission: &str) -> bool {
        self.permissions.contains(permission)
    }

    pub fn signed_in(&self) -> bool {
        self.page != ScreenId::Login
    }
}
