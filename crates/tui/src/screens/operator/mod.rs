//! The Operator section (`5`, decisions K1, K12 and K18): the read-only operator screens, one
//! module each under `screens/operator/`. This file is the section's only link to the root:
//! the [`Screen`]s, the sub-tabs, the bindings, and the routing of messages, ticks and actions.
//!
//! | Screen | Module | Refresh |
//! | --- | --- | --- |
//! | Overview | `overview.rs` | 5 s |
//! | Shards: the shard grid | `shards.rs` | 5 s |
//! | Tenants: the paged table | `tenants.rs` | 60 s |
//! | Tenant: the tenant modal | `tenant.rs` | on open, `Ctrl+r` |
//! | Moves: the timeline | `moves.rs` | 5 s |
//! | Move: the move modal | `move_detail.rs` | on open, `Ctrl+r` |
//! | Usage: bars per shard and the largest tenants | `usage.rs` | 60 s |
//! | Jobs: the backlog per shard and kind | `jobs.rs` | 15 s |
//!
//! The modals load once when they open and again on `Ctrl+r`: the root reports no screen as
//! visible while a modal is open, so nothing polls under or inside it.
//!
//! Screens refresh only while visible ([`tick`]), one request each at a time, backing off on
//! failures and stopping after a 403 until `Ctrl+r` ([`crate::refresh::Poller`], K7). A failed
//! refresh keeps the last answer, marked stale; a shard a report could not reach is shown as
//! unavailable with the reason, never as zero (K18).
//!
//! The section shows only with `drive.operator.read` in `installPermissions` and the
//! `rustdrive:admin` scope ([`NEED`]). A 404 from a list route means the server's operator API is
//! off: [`State::take_switched_off`] tells the root to hide the section (D.7).

mod jobs;
mod live;
mod move_detail;
mod moves;
mod overview;
mod paged;
mod parts;
mod shards;
mod tenant;
mod tenants;
mod usage;

use std::time::Duration;

use termite::Node;
use uuid::Uuid;

use self::live::{Clock, Live};
pub use self::parts::Frame;
use super::{AREA_SCREEN_KEYS, Delivery, ScreenId, login};
use crate::caps::{Capabilities, Need};
use crate::cmd::Cmd as RootCmd;
use crate::keys::{Action as RootAction, Binding};
use crate::msg::Msg as RootMsg;
use crate::nav::SubTab;
use crate::remote::operator::types::{
    JobBacklog, Move, MoveDetail, MoveQuery, Overview, ShardList, Tenant, TenantDetail,
    TenantQuery, UsageReport,
};
use crate::remote::{Remote, RemoteError, RemoteResult};

/// What every operator screen needs: the installation permission and the admin scope.
pub const NEED: Need = super::home::INSTALL;

/// The installation permission the section needs (`installPermissions`).
pub const PERMISSION: &str = "drive.operator.read";

/// Node keys of the operator screens start here; each screen owns [`AREA_SCREEN_KEYS`] of them.
const KEYS: u64 = 2_000_000;

/// How many of the largest tenants the usage screen asks for.
const TOP: u16 = 20;
/// Tenants and moves a page.
const PAGE_SIZE: u16 = 100;

/// Every operator screen: sub-tabs, and the modals they open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Screen {
    Overview,
    Shards,
    Tenants,
    Moves,
    Usage,
    Jobs,
    /// The tenant modal, over Tenants.
    Tenant,
    /// The move modal, over Moves.
    Move,
}

impl Screen {
    pub const ALL: [Self; 8] = [
        Self::Overview,
        Self::Shards,
        Self::Tenants,
        Self::Moves,
        Self::Usage,
        Self::Jobs,
        Self::Tenant,
        Self::Move,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Shards => "Shards",
            Self::Tenants => "Tenants",
            Self::Moves => "Moves",
            Self::Usage => "Usage",
            Self::Jobs => "Jobs",
            Self::Tenant => "Tenant",
            Self::Move => "Move",
        }
    }

    /// Screens with a table, where the shared list keys (`j`/`k`, `g g`/`G`) apply.
    pub fn is_list(self) -> bool {
        matches!(self, Self::Tenants | Self::Moves | Self::Jobs)
    }

    /// Screens with a form, where `Enter`, `Tab` and `Backspace` edit it.
    pub fn is_form(self) -> bool {
        false
    }

    /// Screens where plain characters are text, not key bindings.
    pub fn takes_text(self) -> bool {
        false
    }

    pub fn is_modal(self) -> bool {
        matches!(self, Self::Tenant | Self::Move)
    }

    pub fn key_base(self) -> u64 {
        let index = Self::ALL.iter().position(|s| *s == self).unwrap_or(0);
        KEYS + index as u64 * AREA_SCREEN_KEYS
    }

    /// The root's id of this screen.
    pub const fn id(self) -> ScreenId {
        ScreenId::Operator(self)
    }
}

/// The section's sub-tabs, in order.
pub const TABS: &[SubTab] = &[
    SubTab::needing("Overview", Screen::Overview.id(), NEED),
    SubTab::needing("Shards", Screen::Shards.id(), NEED),
    SubTab::needing("Tenants", Screen::Tenants.id(), NEED),
    SubTab::needing("Moves", Screen::Moves.id(), NEED),
    SubTab::needing("Usage", Screen::Usage.id(), NEED),
    SubTab::needing("Jobs", Screen::Jobs.id(), NEED),
];

/// Each operator screen's bindings, after the shell's in the palette and `docs/tui.md`.
pub const BINDINGS: &[&[Binding]] = &[tenants::BINDINGS, moves::BINDINGS];

/// Actions only operator screens handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    /// Open the selected row's detail.
    Detail,
    /// The next shard filter (tenants).
    ShardFilter,
    /// The next state filter (tenants, moves).
    StateFilter,
    /// The next size order (tenants).
    Sort,
}

/// The operator screens' data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    clock: Clock,
    pub overview: Report<Overview>,
    pub shards: Report<ShardList>,
    pub tenants: tenants::State,
    pub tenant: Report<TenantDetail>,
    pub moves: moves::State,
    pub move_detail: Report<MoveDetail>,
    pub usage: Report<UsageReport>,
    pub jobs: jobs::State,
    /// A list route answered 404: the server's operator API is off. The root takes it.
    switched_off: bool,
    /// A list route answered 404 in this session: the section stays hidden until it ends,
    /// even when `GET /v1/me` is read again.
    api_off: bool,
}

impl Default for State {
    fn default() -> Self {
        let s = Duration::from_secs;
        // Modals never poll (see the module docs): their interval only spaces the loads
        // `shown` asks for, and `target` resets it for every row opened.
        Self {
            clock: Clock::default(),
            overview: Report::every(s(5), Request::Overview),
            shards: Report::every(s(5), Request::Shards),
            tenants: tenants::State::default(),
            tenant: Report::every(s(30), Request::Tenant(String::new())),
            moves: moves::State::default(),
            move_detail: Report::every(s(30), Request::Move(Uuid::nil())),
            usage: Report::every(s(60), Request::Usage),
            jobs: jobs::State::default(),
            switched_off: false,
            api_off: false,
        }
    }
}

impl State {
    /// Takes `other`'s clock reading: the runtime compares states around a tick without it,
    /// since the clock moving is not a change to show.
    pub fn align_clock(&mut self, other: &Self) {
        self.clock.now = other.clock.now;
    }

    /// Drops what the ended session loaded. The clock keeps counting requests, so no reply
    /// still in flight lands in the next session.
    pub fn forget(&mut self) {
        *self = Self {
            clock: self.clock,
            ..Self::default()
        };
    }

    /// Whether a list route answered 404 since the last call: the server's operator API is
    /// off (K18). The root then hides the section.
    pub fn take_switched_off(&mut self) -> bool {
        std::mem::take(&mut self.switched_off)
    }

    /// Takes the section away from `caps` once the operator API answered 404 in this session,
    /// so a re-read of `GET /v1/me` does not bring it back.
    pub fn restrict(&self, caps: &mut Capabilities) {
        if self.api_off {
            caps.install.remove(PERMISSION);
        }
    }

    /// Why `5` opens nothing, when the reason is the server rather than the caller's grants.
    pub fn closed_reason(&self) -> Option<&'static str> {
        self.api_off.then_some("the server's operator API is off")
    }

    /// The request `screen` sends now: due on its schedule, or a `manual` refresh (`Ctrl+r`).
    fn refresh(&mut self, screen: Screen, manual: bool) -> Option<Cmd> {
        let mut clock = self.clock;
        let polled = self.polled(screen);
        let cmd = if manual {
            polled.retry(&mut clock)
        } else {
            polled.poll(&mut clock, true)
        };
        self.clock = clock;
        cmd
    }

    fn polled(&mut self, screen: Screen) -> &mut dyn Polled {
        match screen {
            Screen::Overview => &mut self.overview,
            Screen::Shards => &mut self.shards,
            Screen::Tenants => &mut self.tenants,
            Screen::Tenant => &mut self.tenant,
            Screen::Moves => &mut self.moves,
            Screen::Move => &mut self.move_detail,
            Screen::Usage => &mut self.usage,
            Screen::Jobs => &mut self.jobs,
        }
    }
}

/// A screen with a refresh schedule.
trait Polled {
    /// The request to send now, if a refresh is due for a screen that is (or is not) visible.
    fn poll(&mut self, clock: &mut Clock, visible: bool) -> Option<Cmd>;
    /// `Ctrl+r`: the request to send now, if a manual refresh may run.
    fn retry(&mut self, clock: &mut Clock) -> Option<Cmd>;
}

/// One operator answer and the request that refreshes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report<T> {
    pub live: Live<T>,
    request: Request,
}

impl<T> Report<T> {
    fn every(interval: Duration, request: Request) -> Self {
        Self {
            live: Live::every(interval),
            request,
        }
    }

    /// Shows the answer to `request` from now on: a detail modal opening on another row.
    fn target(&mut self, request: Request) {
        self.request = request;
        self.live.forget();
    }

    fn accept(&mut self, id: u64, now: Duration, result: RemoteResult<T>) -> Option<RemoteError> {
        if self.live.accept(id, now, result) {
            self.live.error.clone()
        } else {
            None
        }
    }
}

impl<T> Polled for Report<T> {
    fn poll(&mut self, clock: &mut Clock, visible: bool) -> Option<Cmd> {
        let id = self.live.poll(clock, visible)?;
        Some(Cmd::Load {
            id,
            request: self.request.clone(),
        })
    }

    fn retry(&mut self, clock: &mut Clock) -> Option<Cmd> {
        if self.live.retry(clock) {
            self.poll(clock, true)
        } else {
            None
        }
    }
}

/// One operator request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Overview,
    Shards,
    Tenants(TenantQuery),
    /// A tenant's detail, by organization.
    Tenant(String),
    Moves(MoveQuery),
    Move(Uuid),
    Usage,
    Jobs,
}

impl Request {
    /// The screen the answer goes to.
    pub fn screen(&self) -> Screen {
        match self {
            Self::Overview => Screen::Overview,
            Self::Shards => Screen::Shards,
            Self::Tenants(_) => Screen::Tenants,
            Self::Tenant(_) => Screen::Tenant,
            Self::Moves(_) => Screen::Moves,
            Self::Move(_) => Screen::Move,
            Self::Usage => Screen::Usage,
            Self::Jobs => Screen::Jobs,
        }
    }
}

/// The answers, each with the ID of the request it answers; the larger ones boxed, as the
/// root message carries them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Overview(u64, Box<RemoteResult<Overview>>),
    Shards(u64, RemoteResult<ShardList>),
    Tenants(u64, RemoteResult<paged::Page<Tenant>>),
    Tenant(u64, Box<RemoteResult<TenantDetail>>),
    Moves(u64, RemoteResult<paged::Page<Move>>),
    Move(u64, Box<RemoteResult<MoveDetail>>),
    Usage(u64, RemoteResult<UsageReport>),
    Jobs(u64, RemoteResult<JobBacklog>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Load { id: u64, request: Request },
}

impl Cmd {
    /// The screen that receives this command's failure (a [`ScreenId::Operator`]).
    pub fn screen(&self) -> ScreenId {
        let Self::Load { request, .. } = self;
        request.screen().id()
    }
}

/// `cmd` for the root.
fn load(cmd: Option<Cmd>) -> Vec<RootCmd> {
    cmd.map(RootCmd::Operator).into_iter().collect()
}

/// An answer arrived: keep it, or the error of the request it answers.
pub fn update(state: &mut State, msg: Msg) -> Vec<RootCmd> {
    let now = state.clock.now;
    let (screen, error) = match msg {
        Msg::Overview(id, result) => (Screen::Overview, state.overview.accept(id, now, *result)),
        Msg::Shards(id, result) => (Screen::Shards, state.shards.accept(id, now, result)),
        Msg::Tenants(id, result) => (Screen::Tenants, state.tenants.accept(id, now, result)),
        Msg::Tenant(id, result) => (Screen::Tenant, state.tenant.accept(id, now, *result)),
        Msg::Moves(id, result) => (Screen::Moves, state.moves.list.accept(id, now, result)),
        Msg::Move(id, result) => (Screen::Move, state.move_detail.accept(id, now, *result)),
        Msg::Usage(id, result) => (Screen::Usage, state.usage.accept(id, now, result)),
        Msg::Jobs(id, result) => (Screen::Jobs, state.jobs.report.accept(id, now, result)),
    };
    match error {
        Some(error) => failed(state, screen, error),
        None => Vec::new(),
    }
}

/// A refresh of `screen` failed; the screen already shows it. An ended session goes back to
/// sign-in; a denial re-reads the caller's grants (K8); a 404 from a list route means the
/// operator API is off. Anything else (503, 429, unreachable) only backs off: it is never
/// taken as a denial.
fn failed(state: &mut State, screen: Screen, error: RemoteError) -> Vec<RootCmd> {
    match error {
        RemoteError::Unauthenticated => vec![RootCmd::Fail {
            screen: screen.id(),
            error,
        }],
        RemoteError::Forbidden { .. } => vec![RootCmd::Login(login::Cmd::Identify)],
        RemoteError::NotFound if !screen.is_modal() => {
            state.switched_off = true;
            state.api_off = true;
            Vec::new()
        }
        _ => Vec::new(),
    }
}

/// Hands a key or palette action to `screen`. Failures are already on the screen, so a
/// [`Delivery::Failed`] changes nothing.
#[expect(
    clippy::needless_pass_by_value,
    reason = "the signature every section's deliver shares"
)]
pub fn deliver(state: &mut State, screen: Screen, delivery: Delivery) -> Vec<RootCmd> {
    let Delivery::Action(action) = delivery else {
        return Vec::new();
    };
    if action == RootAction::RefreshNow {
        return load(state.refresh(screen, true));
    }
    let clock = &mut state.clock;
    match screen {
        Screen::Tenants => tenants::act(&mut state.tenants, &mut state.tenant, clock, action),
        Screen::Moves => moves::act(&mut state.moves, &mut state.move_detail, clock, action),
        Screen::Jobs => {
            jobs::act(&mut state.jobs, action);
            Vec::new()
        }
        _ => Vec::new(),
    }
}

/// The console's clock moved to `now` (time since the session started). `visible` is the
/// screen of this section on screen with nothing over it and the terminal focused, if any:
/// only it may poll, through its [`crate::refresh::Poller`] (K7). An idle tick returns nothing.
pub fn tick(state: &mut State, visible: Option<Screen>, now: Duration) -> Vec<RootCmd> {
    state.clock.now = now;
    match visible {
        Some(screen) => load(state.refresh(screen, false)),
        None => Vec::new(),
    }
}

/// `screen` became visible: load it now if it is due, rather than at the next tick.
pub fn shown(state: &mut State, screen: Screen) -> Vec<RootCmd> {
    load(state.refresh(screen, false))
}

pub async fn run(cmd: Cmd, remote: &dyn Remote) -> RootMsg {
    let Cmd::Load { id, request } = cmd;
    let msg = match request {
        Request::Overview => Msg::Overview(id, Box::new(remote.overview().await)),
        Request::Shards => Msg::Shards(id, remote.shards().await),
        Request::Tenants(query) => Msg::Tenants(id, tenants::fetch(remote, &query).await),
        Request::Tenant(org) => Msg::Tenant(id, Box::new(remote.tenant(&org).await)),
        Request::Moves(query) => Msg::Moves(id, moves::fetch(remote, &query).await),
        Request::Move(move_id) => Msg::Move(id, Box::new(remote.move_detail(move_id).await)),
        Request::Usage => Msg::Usage(id, remote.install_usage(TOP).await),
        Request::Jobs => Msg::Jobs(id, remote.job_backlog().await),
    };
    RootMsg::Operator(msg)
}

pub fn view(state: &State, screen: Screen, frame: &Frame<'_>) -> Node {
    let base = screen.key_base();
    match screen {
        Screen::Overview => overview::view(&state.overview.live, base, frame),
        Screen::Shards => shards::view(&state.shards.live, base, frame),
        Screen::Tenants => tenants::view(&state.tenants, base, frame),
        Screen::Tenant => tenant::view(&state.tenant.live, base, frame),
        Screen::Moves => moves::view(&state.moves, base, frame),
        Screen::Move => move_detail::view(&state.move_detail.live, base, frame),
        Screen::Usage => usage::view(&state.usage.live, base, frame),
        Screen::Jobs => jobs::view(&state.jobs, base, frame),
    }
}

#[cfg(test)]
mod tests;
