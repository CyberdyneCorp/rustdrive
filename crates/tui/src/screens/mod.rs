//! One module per screen (decision D-4c.7 C6). Each has the same shape:
//!
//! - `State`: the screen's part of [`crate::State`];
//! - `Msg`: its messages, always with `Action(Action)` (a key or palette action routed to it)
//!   and `Failed(RemoteError)` (one of its commands failed; the root has already shown it);
//! - `Cmd`: the remote work it asks for, run by [`run`] off the UI thread;
//! - `update(&mut State, Msg) -> Vec<crate::Cmd>`, plain Rust without I/O;
//! - `view(&State) -> Node`, a pure function of the state.
//!
//! Screens never touch each other's state. A screen that needs a root action (open a modal,
//! show another page) returns [`crate::Cmd::Action`].
//!
//! Pages are the sub-tabs of the console's sections ([`crate::nav`]). The Admin and Operator
//! sections keep their screens in [`admin`] and [`operator`], which the root reaches through one
//! variant each of [`ScreenId`], [`crate::Msg`], [`crate::Cmd`] and [`crate::keys::Action`].

pub mod activity;
pub mod admin;
pub mod audit;
pub mod browser;
pub mod home;
pub mod login;
pub mod operator;
pub mod palette;
pub mod preview;
pub mod queue;
pub mod search;
pub mod share;

use uuid::Uuid;

use crate::keys::Action;
use crate::remote::RemoteError;

/// Node keys each admin or operator screen owns (see [`ScreenId::key_base`]).
const AREA_SCREEN_KEYS: u64 = 100_000;

/// Every screen. Pages fill the window (the sign-in page, or a section's sub-tab); modals open
/// over a page. Admin and operator screens are listed in their own modules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScreenId {
    Login,
    Home,
    Browser,
    Queue,
    Activity,
    Preview,
    Share,
    Search,
    Palette,
    Audit,
    Admin(admin::Screen),
    Operator(operator::Screen),
}

impl ScreenId {
    /// The screens of this module, without the admin and operator ones.
    const SHELL: [Self; 10] = [
        Self::Login,
        Self::Browser,
        Self::Queue,
        Self::Activity,
        Self::Preview,
        Self::Search,
        Self::Palette,
        Self::Share,
        Self::Audit,
        Self::Home,
    ];

    /// Every screen.
    pub fn all() -> impl Iterator<Item = Self> {
        let admin = admin::Screen::ALL.into_iter().map(Self::Admin);
        let operator = operator::Screen::ALL.into_iter().map(Self::Operator);
        Self::SHELL.into_iter().chain(admin).chain(operator)
    }

    pub fn is_modal(self) -> bool {
        match self {
            Self::Admin(screen) => screen.is_modal(),
            Self::Operator(screen) => screen.is_modal(),
            _ => matches!(
                self,
                Self::Preview | Self::Share | Self::Search | Self::Palette | Self::Audit
            ),
        }
    }

    /// Screens with a prompt or form, where plain characters are text, not key bindings.
    pub fn takes_text(self) -> bool {
        match self {
            Self::Admin(screen) => screen.takes_text(),
            Self::Operator(screen) => screen.takes_text(),
            _ => matches!(self, Self::Search | Self::Palette | Self::Share),
        }
    }

    /// Screens with a list, where the shared list keys apply ([`crate::keys::Scope::Lists`]).
    pub fn is_list(self) -> bool {
        match self {
            Self::Admin(screen) => screen.is_list(),
            Self::Operator(screen) => screen.is_list(),
            _ => matches!(
                self,
                Self::Home
                    | Self::Browser
                    | Self::Queue
                    | Self::Activity
                    | Self::Search
                    | Self::Palette
            ),
        }
    }

    /// Screens with a form, where the form keys apply ([`crate::keys::Scope::Forms`]).
    pub fn is_form(self) -> bool {
        match self {
            Self::Admin(screen) => screen.is_form(),
            Self::Operator(screen) => screen.is_form(),
            _ => matches!(
                self,
                Self::Login | Self::Search | Self::Palette | Self::Share
            ),
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Login => "Sign in",
            Self::Home => "Home",
            Self::Browser => "Browser",
            Self::Queue => "Transfers",
            Self::Activity => "Activity",
            Self::Preview => "Preview",
            Self::Share => "Share",
            Self::Search => "Search",
            Self::Palette => "Commands",
            Self::Audit => "Audit verify",
            Self::Admin(screen) => screen.title(),
            Self::Operator(screen) => screen.title(),
        }
    }

    /// The first Termite node key of this screen's view. Each screen of this module owns the
    /// 1,000 keys from here, each admin or operator screen 100,000, so views never collide.
    pub fn key_base(self) -> u64 {
        match self {
            Self::Admin(screen) => screen.key_base(),
            Self::Operator(screen) => screen.key_base(),
            _ => {
                let index = Self::SHELL.iter().position(|s| *s == self).unwrap_or(0);
                (index as u64 + 1) * 1_000
            }
        }
    }
}

/// What the root hands a screen: a key or palette action, or the failure of one of its
/// commands (already shown on the notice line).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
    Action(Action),
    Failed(RemoteError),
}

/// The node an action applies to, handed from the browser to a modal (preview, share).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub id: Uuid,
    pub name: String,
    pub is_folder: bool,
}
