//! The Operator section (`5`, decisions K1 and K12): one module per read-only operator screen,
//! `screens/operator/<name>.rs`, each with the shape of every screen (`State`, `Msg`, `Cmd`,
//! `update`, `run`, `view`; see [`crate::screens`]). This file is the section's only link to the
//! root, so screens are added here and nowhere else:
//!
//! 1. a [`Screen`] variant, listed in [`Screen::ALL`] and in the `match`es of its methods;
//! 2. its sub-tab in [`TABS`], needing `Need::Install("drive.operator.read")`
//!    ([`crate::caps::Need`]);
//! 3. its bindings: a `pub const BINDINGS: &[Binding]` in the screen's module, listed in
//!    [`BINDINGS`] (actions of its own are [`Action`] variants, wrapped as
//!    [`crate::keys::Action::Operator`]);
//! 4. a field in [`State`] (and its `forget` in [`State::forget`]), a variant in [`Msg`] and
//!    in [`Cmd`], and an arm in [`update`], [`deliver`], [`shown`], [`run`] and [`view`].
//!
//! Its remote calls are [`crate::remote::OperatorRemote`] methods (`remote/operator/`).

use termite::Node;

use super::{AREA_SCREEN_KEYS, Delivery, ScreenId};
use crate::cmd::Cmd as RootCmd;
use crate::keys::Binding;
use crate::msg::Msg as RootMsg;
use crate::nav::SubTab;
use crate::remote::Remote;

/// Node keys of the operator screens start here; each screen owns [`AREA_SCREEN_KEYS`] of them.
const KEYS: u64 = 2_000_000;

/// Every operator screen: sub-tabs, and the modals they open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Screen {}

impl Screen {
    pub const ALL: [Self; 0] = [];

    pub fn title(self) -> &'static str {
        match self {}
    }

    /// Screens with a table, where the shared list keys (`j`/`k`, `g g`/`G`) apply.
    pub fn is_list(self) -> bool {
        match self {}
    }

    /// Screens with a form, where `Enter`, `Tab` and `Backspace` edit it.
    pub fn is_form(self) -> bool {
        match self {}
    }

    /// Screens where plain characters are text, not key bindings.
    pub fn takes_text(self) -> bool {
        match self {}
    }

    pub fn is_modal(self) -> bool {
        match self {}
    }

    pub fn key_base(self) -> u64 {
        let index = Self::ALL.iter().position(|s| *s == self).unwrap_or(0);
        KEYS + index as u64 * AREA_SCREEN_KEYS
    }
}

/// The section's sub-tabs, in order.
pub const TABS: &[SubTab] = &[];

/// Each operator screen's bindings, after the shell's in the palette and `docs/tui.md`.
pub const BINDINGS: &[&[Binding]] = &[];

/// Actions only operator screens handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {}

/// One sub-state per operator screen.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {}

impl State {
    /// Drops what the ended session loaded, keeping each screen's request counter moving so
    /// no reply still in flight lands in the next session.
    pub fn forget(&mut self) {}
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {}

impl Cmd {
    /// The screen that receives this command's failure (a [`ScreenId::Operator`]).
    pub fn screen(&self) -> ScreenId {
        match *self {}
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "no operator message yet; the signature is the one every screen shares"
)]
pub fn update(_state: &mut State, msg: Msg) -> Vec<RootCmd> {
    match msg {}
}

/// Hands a key or palette action, or a failure, to `screen`.
pub fn deliver(_state: &mut State, screen: Screen, _delivery: Delivery) -> Vec<RootCmd> {
    match screen {}
}

/// The console's clock moved to `now` (time since the session started). `visible` is the
/// screen of this section on screen with nothing over it and the terminal focused, if any:
/// only it may poll, through its [`crate::refresh::Poller`] (K7). An idle tick returns nothing.
pub fn tick(
    _state: &mut State,
    visible: Option<Screen>,
    _now: std::time::Duration,
) -> Vec<RootCmd> {
    match visible {
        None => Vec::new(),
        Some(screen) => match screen {},
    }
}

/// `screen` became visible: start loading or polling it.
pub fn shown(_state: &mut State, screen: Screen) -> Vec<RootCmd> {
    match screen {}
}

#[expect(
    clippy::unused_async,
    reason = "no operator screen yet; the signature is the one every screen shares"
)]
pub async fn run(cmd: Cmd, _remote: &dyn Remote) -> RootMsg {
    match cmd {}
}

pub fn view(_state: &State, screen: Screen) -> Node {
    match screen {}
}
