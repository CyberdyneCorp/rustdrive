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

pub mod activity;
pub mod audit;
pub mod browser;
pub mod login;
pub mod palette;
pub mod preview;
pub mod queue;
pub mod search;
pub mod share;

use uuid::Uuid;

/// Every screen. Pages fill the window; modals open over a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScreenId {
    Login,
    Browser,
    Queue,
    Activity,
    Preview,
    Share,
    Search,
    Palette,
    Audit,
}

impl ScreenId {
    pub const ALL: [Self; 9] = [
        Self::Login,
        Self::Browser,
        Self::Queue,
        Self::Activity,
        Self::Preview,
        Self::Share,
        Self::Search,
        Self::Palette,
        Self::Audit,
    ];

    pub fn is_modal(self) -> bool {
        matches!(
            self,
            Self::Preview | Self::Share | Self::Search | Self::Palette | Self::Audit
        )
    }

    /// Screens with a prompt or form, where plain characters are text, not key bindings.
    pub fn takes_text(self) -> bool {
        matches!(self, Self::Search | Self::Palette | Self::Share)
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Login => "Sign in",
            Self::Browser => "Browser",
            Self::Queue => "Transfers",
            Self::Activity => "Activity",
            Self::Preview => "Preview",
            Self::Share => "Share",
            Self::Search => "Search",
            Self::Palette => "Commands",
            Self::Audit => "Audit verify",
        }
    }

    /// The first Termite node key of this screen's view. Each screen owns the 1,000 keys from
    /// here, so views never collide.
    pub fn key_base(self) -> u64 {
        let index = Self::ALL.iter().position(|s| *s == self).unwrap_or(0);
        (index as u64 + 1) * 1_000
    }
}

/// The node an action applies to, handed from the browser to a modal (preview, share).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub id: Uuid,
    pub name: String,
    pub is_folder: bool,
}
