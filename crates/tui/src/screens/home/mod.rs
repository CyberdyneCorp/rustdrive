//! Home (`1`), the dashboard the console opens on (decision K5): tiles that each load on their
//! own, show a skeleton while loading and their own error.
//!
//! - **Recent files**: the newest files changed in the last 7 days, for everyone.
//! - **Storage**: the organization's used bytes against its limit and level, and the caller's
//!   cap, for everyone (`GET /v1/usage`).
//! - **Throughput**: the TUI's own transfer queue, bytes per second up and down over 5 min.
//! - **Activity**: change-feed events per minute over the last 60 min, counted since the TUI
//!   started (the feed answers no history by time), and the last events.
//! - **Jobs** and **Keys**: for admins (`drive.admin.jobs`, `drive.admin.keys` and the
//!   `rustdrive:admin` scope).
//! - **Install**: the operator overview, for holders of `drive.operator.read`.
//! - **Alerts**: built from what the other tiles and screens loaded, never invented; each names
//!   its source and opens its screen (`Enter`, or a click).
//!
//! Tiles poll through [`Poller`]s only while Home is visible and the terminal has focus. A tile
//! the caller may not use is left out; one missing only the admin scope says how to get it.
//!
//! This module holds the tiles' state, `update` and the loads; `alerts.rs` derives the alerts
//! and `view.rs` draws the dashboard.

use std::collections::VecDeque;
use std::time::Duration;

use time::OffsetDateTime;

use super::ScreenId;
use crate::caps::{ADMIN_SCOPE, Capabilities, Need};
use crate::cmd::Cmd as RootCmd;
use crate::keys::Action;
use crate::msg::Msg as RootMsg;
use crate::refresh::Poller;
use crate::remote::admin::types::{JobsHealth, KeysHealth, RotationState};
use crate::remote::operator::types::Overview;
use crate::remote::{Remote, RemoteError, SearchHit, StorageUsage};
use crate::screens::{login, queue};

/// What the Jobs tile needs.
pub const JOBS: Need = Need::All(&[
    Need::Permission("drive.admin.jobs"),
    Need::Scope(ADMIN_SCOPE),
]);
/// What the Keys tile needs.
pub const KEYS: Need = Need::All(&[
    Need::Permission("drive.admin.keys"),
    Need::Scope(ADMIN_SCOPE),
]);
/// What the Install tile needs.
pub const INSTALL: Need = Need::All(&[
    Need::Install("drive.operator.read"),
    Need::Scope(ADMIN_SCOPE),
]);

/// Files the Recent tile lists.
pub const RECENT: usize = 10;
/// How far back "recent" reaches.
const RECENT_DAYS: i64 = 7;
/// Throughput buckets: 60 of 5 s, the last 5 minutes.
const THROUGHPUT_BUCKET: Duration = Duration::from_secs(5);
/// Activity buckets: 60 of a minute, the last hour.
const ACTIVITY_BUCKET: Duration = Duration::from_secs(60);
const BUCKETS: usize = 60;
/// How many buckets before the newest a series keeps.
#[expect(clippy::cast_possible_wrap, reason = "BUCKETS is 60")]
const WINDOW: i64 = BUCKETS as i64 - 1;

/// The dashboard's tiles that load from the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TileId {
    Recent,
    Usage,
    Jobs,
    Keys,
    Install,
}

impl TileId {
    pub const ALL: [Self; 5] = [
        Self::Recent,
        Self::Usage,
        Self::Jobs,
        Self::Keys,
        Self::Install,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Recent => "Recent files",
            Self::Usage => "Storage",
            Self::Jobs => "Jobs",
            Self::Keys => "Keys",
            Self::Install => "Install",
        }
    }

    pub fn need(self) -> Option<Need> {
        match self {
            Self::Recent | Self::Usage => None,
            Self::Jobs => Some(JOBS),
            Self::Keys => Some(KEYS),
            Self::Install => Some(INSTALL),
        }
    }

    fn interval(self) -> Duration {
        Duration::from_secs(match self {
            Self::Recent | Self::Usage | Self::Keys => 60,
            Self::Jobs | Self::Install => 30,
        })
    }
}

/// One tile's data: the last answer, and the error of the last refresh if it failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tile<T> {
    pub data: Option<T>,
    pub error: Option<RemoteError>,
    pub poller: Poller,
}

impl<T> Tile<T> {
    fn new(id: TileId) -> Self {
        Self {
            data: None,
            error: None,
            poller: Poller::every(id.interval()),
        }
    }
}

/// Amounts added up per time bucket, the newest last. Bucket indexes count from the console's
/// start; history from before it (the demo's, [`demo::seed`]) has negative ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Series {
    bucket: Duration,
    buckets: VecDeque<(i64, u64)>,
}

impl Series {
    fn new(bucket: Duration) -> Self {
        Self {
            bucket,
            buckets: VecDeque::new(),
        }
    }

    fn index(&self, now: Duration) -> i64 {
        i64::try_from(now.as_millis() / self.bucket.as_millis().max(1)).unwrap_or(i64::MAX)
    }

    /// Adds `amount` to the bucket of `now`. Nothing is stored for 0, since [`Self::samples`]
    /// fills missing buckets with 0: an idle clock must not change the state (K4).
    pub fn add(&mut self, now: Duration, amount: u64) {
        if amount == 0 {
            return;
        }
        let index = self.index(now);
        match self.buckets.back_mut() {
            Some((last, value)) if *last == index => *value += amount,
            _ => self.buckets.push_back((index, amount)),
        }
        let oldest = index - WINDOW;
        while self.buckets.front().is_some_and(|(i, _)| *i < oldest) {
            self.buckets.pop_front();
        }
    }

    /// Replaces the series with `history`, oldest first, its last value in the bucket of `now`.
    /// Only the last [`BUCKETS`] values are kept.
    fn seed(&mut self, now: Duration, history: &[u64]) {
        let kept = &history[history.len().saturating_sub(BUCKETS)..];
        let first = self.index(now) + 1 - i64::try_from(kept.len()).unwrap_or(0);
        self.buckets = (first..)
            .zip(kept.iter().copied())
            .filter(|(_, value)| *value > 0)
            .collect();
    }

    /// The last [`BUCKETS`] buckets up to `now`, oldest first; empty ones (and those before
    /// the console started) are 0.
    pub fn samples(&self, now: Duration) -> Vec<u64> {
        let first = self.index(now) - WINDOW;
        let mut out = vec![0; BUCKETS];
        for (index, value) in &self.buckets {
            let slot = usize::try_from(index - first)
                .ok()
                .and_then(|i| out.get_mut(i));
            if let Some(slot) = slot {
                *slot = *value;
            }
        }
        out
    }

    /// The sum over the last `buckets` buckets up to `now`.
    pub fn recent(&self, now: Duration, buckets: usize) -> u64 {
        self.samples(now).iter().rev().take(buckets).sum()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub recent: Tile<Vec<SearchHit>>,
    pub usage: Tile<StorageUsage>,
    pub jobs: Tile<JobsHealth>,
    pub keys: Tile<KeysHealth>,
    pub install: Tile<Overview>,
    pub up: Series,
    pub down: Series,
    pub events: Series,
    /// Bytes the queue had moved at the last tick, up and down.
    moved: (u64, u64),
    /// The selected alert.
    pub cursor: usize,
    /// The console's clock at the last tick.
    pub now: Duration,
    /// Numbers sessions, so a reply from an ended one is dropped.
    pub generation: u64,
}

impl Default for State {
    fn default() -> Self {
        Self {
            recent: Tile::new(TileId::Recent),
            usage: Tile::new(TileId::Usage),
            jobs: Tile::new(TileId::Jobs),
            keys: Tile::new(TileId::Keys),
            install: Tile::new(TileId::Install),
            up: Series::new(THROUGHPUT_BUCKET),
            down: Series::new(THROUGHPUT_BUCKET),
            events: Series::new(ACTIVITY_BUCKET),
            moved: (0, 0),
            cursor: 0,
            now: Duration::ZERO,
            generation: 0,
        }
    }
}

impl State {
    /// Clears the dashboard for a new session; replies to the old one go stale.
    pub fn forget(&mut self) {
        *self = Self {
            generation: self.generation + 1,
            ..Self::default()
        };
    }

    fn poller(&mut self, tile: TileId) -> &mut Poller {
        match tile {
            TileId::Recent => &mut self.recent.poller,
            TileId::Usage => &mut self.usage.poller,
            TileId::Jobs => &mut self.jobs.poller,
            TileId::Keys => &mut self.keys.poller,
            TileId::Install => &mut self.install.poller,
        }
    }

    fn error_mut(&mut self, tile: TileId) -> &mut Option<RemoteError> {
        match tile {
            TileId::Recent => &mut self.recent.error,
            TileId::Usage => &mut self.usage.error,
            TileId::Jobs => &mut self.jobs.error,
            TileId::Keys => &mut self.keys.error,
            TileId::Install => &mut self.install.error,
        }
    }

    /// Change-feed events arrived: they count in the activity sparkline.
    pub fn record_events(&mut self, events: usize) {
        if events > 0 {
            self.events.add(self.now, events as u64);
        }
    }
}

/// What a tick needs to know besides Home's own state.
#[derive(Debug, Clone, Copy)]
pub struct Context<'a> {
    /// Home is the page shown, nothing covers it, and the terminal has focus.
    pub visible: bool,
    pub caps: &'a Capabilities,
    pub queue: &'a queue::State,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Action(Action),
    Failed(RemoteError),
    Loaded {
        generation: u64,
        result: Result<Loaded, (TileId, RemoteError)>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Loaded {
    Recent(Vec<SearchHit>),
    Usage(StorageUsage),
    Jobs(JobsHealth),
    Keys(KeysHealth),
    Install(Box<Overview>),
}

impl Loaded {
    fn tile(&self) -> TileId {
        match self {
            Self::Recent(_) => TileId::Recent,
            Self::Usage(_) => TileId::Usage,
            Self::Jobs(_) => TileId::Jobs,
            Self::Keys(_) => TileId::Keys,
            Self::Install(_) => TileId::Install,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmd {
    Load { tile: TileId, generation: u64 },
}

/// The clock moved to `now`: count the queue's progress and load the tiles that are due.
pub fn tick(state: &mut State, now: Duration, context: Context<'_>) -> Vec<RootCmd> {
    state.now = now;
    let moved = moved(context.queue);
    state.up.add(now, moved.0.saturating_sub(state.moved.0));
    state.down.add(now, moved.1.saturating_sub(state.moved.1));
    state.moved = moved;
    let mut cmds = Vec::new();
    for tile in TileId::ALL {
        let usable = context.caps.allows(tile.need());
        if usable && state.poller(tile).poll(now, context.visible) {
            cmds.push(RootCmd::Home(Cmd::Load {
                tile,
                generation: state.generation,
            }));
        }
    }
    cmds
}

/// The bytes the queue has moved, up and down.
fn moved(queue: &queue::State) -> (u64, u64) {
    let mut moved = (0, 0);
    for item in &queue.items {
        match item.transfer.direction {
            crate::remote::Direction::Upload => moved.0 += item.done,
            crate::remote::Direction::Download => moved.1 += item.done,
        }
    }
    moved
}

/// `Ctrl+r`: every tile at the next tick, also those a denial stopped; `false` within a second
/// of the last time.
pub fn retry(state: &mut State) -> bool {
    let now = state.now;
    let mut any = false;
    for tile in TileId::ALL {
        any |= state.poller(tile).retry(now);
    }
    any
}

pub fn update(state: &mut State, msg: Msg) -> Vec<RootCmd> {
    match msg {
        Msg::Loaded { generation, result } if generation == state.generation => {
            on_loaded(state, result)
        }
        Msg::Action(Action::Down) => {
            state.cursor = state.cursor.saturating_add(1);
            Vec::new()
        }
        Msg::Action(Action::Up) => {
            state.cursor = state.cursor.saturating_sub(1);
            Vec::new()
        }
        Msg::Action(Action::Top) => {
            state.cursor = 0;
            Vec::new()
        }
        Msg::Loaded { .. } | Msg::Action(_) | Msg::Failed(_) => Vec::new(),
    }
}

fn on_loaded(state: &mut State, result: Result<Loaded, (TileId, RemoteError)>) -> Vec<RootCmd> {
    let now = state.now;
    match result {
        Ok(loaded) => {
            let tile = loaded.tile();
            state.poller(tile).succeeded(now);
            *state.error_mut(tile) = None;
            store(state, loaded);
            Vec::new()
        }
        Err((_, RemoteError::Unauthenticated)) => vec![RootCmd::Fail {
            screen: ScreenId::Home,
            error: RemoteError::Unauthenticated,
        }],
        Err((tile, error)) => {
            state.poller(tile).failed(now, &error);
            let denied = matches!(error, RemoteError::Forbidden { .. });
            *state.error_mut(tile) = Some(error);
            // A denial of a tile the caller seemed to hold: read the grants again (K8).
            if denied {
                vec![RootCmd::Login(login::Cmd::Identify)]
            } else {
                Vec::new()
            }
        }
    }
}

fn store(state: &mut State, loaded: Loaded) {
    match loaded {
        Loaded::Recent(files) => state.recent.data = Some(files),
        Loaded::Usage(usage) => state.usage.data = Some(usage),
        Loaded::Jobs(jobs) => state.jobs.data = Some(jobs),
        Loaded::Keys(keys) => {
            // Keys poll faster while a rotation runs.
            let running = keys
                .rotation
                .as_ref()
                .is_some_and(|r| r.state == RotationState::Running);
            let every = Duration::from_secs(if running { 10 } else { 60 });
            state.keys.poller.set_interval(every, state.now);
            state.keys.data = Some(keys);
        }
        Loaded::Install(overview) => state.install.data = Some(*overview),
    }
}

pub async fn run(cmd: Cmd, remote: &dyn Remote) -> RootMsg {
    let Cmd::Load { tile, generation } = cmd;
    let result = match tile {
        TileId::Recent => {
            let since = OffsetDateTime::now_utc() - time::Duration::days(RECENT_DAYS);
            remote.recent_files(since, RECENT).await.map(Loaded::Recent)
        }
        TileId::Usage => remote.usage().await.map(Loaded::Usage),
        TileId::Jobs => remote.jobs_health().await.map(Loaded::Jobs),
        TileId::Keys => remote.keys_health().await.map(Loaded::Keys),
        TileId::Install => remote
            .overview()
            .await
            .map(|o| Loaded::Install(Box::new(o))),
    };
    RootMsg::Home(Msg::Loaded {
        generation,
        result: result.map_err(|error| (tile, error)),
    })
}

mod alerts;
pub mod demo;
mod view;

pub use alerts::{Alert, alerts};
pub use view::{clicked, view};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nav::everything;

    const S: Duration = Duration::from_secs(1);

    fn context<'a>(caps: &'a Capabilities, queue: &'a queue::State) -> Context<'a> {
        Context {
            visible: true,
            caps,
            queue,
        }
    }

    fn loads(cmds: &[RootCmd]) -> Vec<TileId> {
        cmds.iter()
            .filter_map(|c| match c {
                RootCmd::Home(Cmd::Load { tile, .. }) => Some(*tile),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_member_loads_recent_files_and_storage_and_an_admin_every_tile() {
        let queue = queue::State::default();
        let member = Capabilities::default();
        let mut home = State::default();
        assert_eq!(
            loads(&tick(&mut home, S, context(&member, &queue))),
            [TileId::Recent, TileId::Usage]
        );
        let admin = everything();
        let mut home = State::default();
        assert_eq!(
            loads(&tick(&mut home, S, context(&admin, &queue))),
            TileId::ALL
        );
    }

    #[test]
    fn nothing_loads_while_hidden_and_an_idle_tick_asks_nothing() {
        let queue = queue::State::default();
        let caps = everything();
        let mut home = State::default();
        let hidden = Context {
            visible: false,
            ..context(&caps, &queue)
        };
        assert_eq!(tick(&mut home, S, hidden), []);
        let cmds = tick(&mut home, 2 * S, context(&caps, &queue));
        assert_eq!(cmds.len(), 5);
        // In flight: the next ticks ask nothing.
        assert_eq!(tick(&mut home, 3 * S, context(&caps, &queue)), []);
    }

    #[test]
    fn a_failing_tile_shows_its_error_and_backs_off_and_a_denial_rereads_the_caller() {
        let queue = queue::State::default();
        let caps = everything();
        let mut home = State::default();
        tick(&mut home, S, context(&caps, &queue));
        let unavailable = RemoteError::Unavailable { retry_after: None };
        let cmds = update(
            &mut home,
            Msg::Loaded {
                generation: 0,
                result: Err((TileId::Jobs, unavailable.clone())),
            },
        );
        assert_eq!(cmds, []);
        assert_eq!(home.jobs.error, Some(unavailable));
        let denied = RemoteError::Forbidden {
            message: "no".into(),
        };
        let cmds = update(
            &mut home,
            Msg::Loaded {
                generation: 0,
                result: Err((TileId::Keys, denied)),
            },
        );
        assert_eq!(cmds, [RootCmd::Login(login::Cmd::Identify)]);
        assert!(home.keys.poller.stopped());
        // Ctrl+r restarts it.
        assert!(retry(&mut home));
        assert!(loads(&tick(&mut home, 2 * S, context(&caps, &queue))).contains(&TileId::Keys));
    }

    #[test]
    fn replies_of_an_ended_session_are_dropped() {
        let mut home = State::default();
        home.forget();
        let cmds = update(
            &mut home,
            Msg::Loaded {
                generation: 0,
                result: Ok(Loaded::Recent(Vec::new())),
            },
        );
        assert_eq!(cmds, []);
        assert_eq!(home.recent.data, None);
    }

    #[test]
    fn series_bucket_and_slide() {
        let mut series = Series::new(Duration::from_secs(60));
        series.add(Duration::from_secs(10), 2);
        series.add(Duration::from_secs(50), 1);
        series.add(Duration::from_secs(70), 4);
        let samples = series.samples(Duration::from_secs(70));
        assert_eq!(samples.len(), BUCKETS);
        assert_eq!(samples[BUCKETS - 2..], [3, 4]);
        let later = series.samples(Duration::from_hours(1));
        assert_eq!(later.len(), BUCKETS);
        assert_eq!(later.iter().sum::<u64>(), 4, "the first minute slid out");
    }

    #[test]
    fn adding_nothing_changes_nothing() {
        let mut series = Series::new(Duration::from_secs(5));
        series.add(Duration::from_secs(1), 3);
        let before = series.clone();
        for seconds in [6, 11, 16, 300] {
            series.add(Duration::from_secs(seconds), 0);
        }
        assert_eq!(series, before, "an idle clock leaves the state as it was");
    }

    #[test]
    fn a_running_rotation_polls_keys_faster() {
        let mut home = State::default();
        let keys = crate::remote::admin::types::KeysHealth {
            rotation: Some(crate::remote::admin::types::Rotation {
                from_version: 1,
                to_version: 2,
                state: RotationState::Running,
                rewrapped: 3,
                started_at: time::OffsetDateTime::UNIX_EPOCH,
                finished_at: None,
            }),
            ..Default::default()
        };
        store(&mut home, Loaded::Keys(keys));
        assert_eq!(home.keys.poller.interval(), 10 * S);
    }
}
