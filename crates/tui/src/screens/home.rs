//! Home (`1`), the dashboard the console opens on (decision K5): tiles that each load on their
//! own, show a skeleton while loading and their own error.
//!
//! - **Recent files**: the newest files changed in the last 7 days, for everyone.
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

use std::collections::VecDeque;
use std::time::Duration;

use termite::{Node, Sparkline, SparklineSample, TextStyle};
use time::OffsetDateTime;

use super::ScreenId;
use crate::caps::{ADMIN_SCOPE, ADMIN_SIGN_IN_HINT, Capabilities, Need, Offer};
use crate::cmd::Cmd as RootCmd;
use crate::keys::Action;
use crate::msg::Msg as RootMsg;
use crate::nav::Section;
use crate::refresh::Poller;
use crate::remote::admin::types::{JobsHealth, KeysHealth, RotationState};
use crate::remote::operator::types::Overview;
use crate::remote::{EntryKind, Remote, RemoteError, SearchHit};
use crate::screens::{login, queue};
use crate::state::Level;
use crate::theme::{Palette, Rgb};
use crate::ui::{age, count, line, meter, panel, rate, skeleton, span, strong};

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

/// The dashboard's tiles that load from the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TileId {
    Recent,
    Jobs,
    Keys,
    Install,
}

impl TileId {
    pub const ALL: [Self; 4] = [Self::Recent, Self::Jobs, Self::Keys, Self::Install];

    pub fn title(self) -> &'static str {
        match self {
            Self::Recent => "Recent files",
            Self::Jobs => "Jobs",
            Self::Keys => "Keys",
            Self::Install => "Install",
        }
    }

    pub fn need(self) -> Option<Need> {
        match self {
            Self::Recent => None,
            Self::Jobs => Some(JOBS),
            Self::Keys => Some(KEYS),
            Self::Install => Some(INSTALL),
        }
    }

    fn interval(self) -> Duration {
        Duration::from_secs(match self {
            Self::Recent | Self::Keys => 60,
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

/// Amounts added up per time bucket, the newest last.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Series {
    bucket: Duration,
    buckets: VecDeque<(u64, u64)>,
}

impl Series {
    fn new(bucket: Duration) -> Self {
        Self {
            bucket,
            buckets: VecDeque::new(),
        }
    }

    fn index(&self, now: Duration) -> u64 {
        u64::try_from(now.as_millis() / self.bucket.as_millis().max(1)).unwrap_or(u64::MAX)
    }

    pub fn add(&mut self, now: Duration, amount: u64) {
        let index = self.index(now);
        match self.buckets.back_mut() {
            Some((last, value)) if *last == index => *value += amount,
            _ => self.buckets.push_back((index, amount)),
        }
        let oldest = index.saturating_sub(BUCKETS as u64 - 1);
        while self.buckets.front().is_some_and(|(i, _)| *i < oldest) {
            self.buckets.pop_front();
        }
    }

    /// The last [`BUCKETS`] buckets up to `now`, oldest first; empty ones (and those before
    /// the console started) are 0.
    pub fn samples(&self, now: Duration) -> Vec<u64> {
        let last = self.index(now) + BUCKETS as u64 - 1;
        let first = last - (BUCKETS as u64 - 1);
        let mut out = vec![0; BUCKETS];
        for (index, value) in &self.buckets {
            let shifted = index + BUCKETS as u64 - 1;
            if (first..=last).contains(&shifted) {
                out[usize::try_from(shifted - first).unwrap_or(0)] = *value;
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
            TileId::Jobs => &mut self.jobs.poller,
            TileId::Keys => &mut self.keys.poller,
            TileId::Install => &mut self.install.poller,
        }
    }

    fn error_mut(&mut self, tile: TileId) -> &mut Option<RemoteError> {
        match tile {
            TileId::Recent => &mut self.recent.error,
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
    Jobs(JobsHealth),
    Keys(KeysHealth),
    Install(Box<Overview>),
}

impl Loaded {
    fn tile(&self) -> TileId {
        match self {
            Self::Recent(_) => TileId::Recent,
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

/// One alert: where it comes from, what it says, and the screen it opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    pub level: Level,
    pub source: &'static str,
    pub text: String,
    pub opens: Action,
}

fn alert(level: Level, source: &'static str, text: String, opens: Action) -> Alert {
    Alert {
        level,
        source,
        text,
        opens,
    }
}

/// The alerts of what has been loaded, most severe first.
pub fn alerts(state: &crate::State) -> Vec<Alert> {
    let mut alerts = Vec::new();
    let failed = state
        .queue
        .items
        .iter()
        .filter(|i| matches!(i.status, queue::Status::Failed(_)))
        .count();
    if failed > 0 {
        let text = format!("{failed} transfer{} failed", plural(failed as u64));
        alerts.push(alert(
            Level::Error,
            "Transfers",
            text,
            Action::Show(ScreenId::Queue),
        ));
    }
    let home = &state.home;
    if let Some(jobs) = &home.jobs.data
        && jobs.dead > 0
    {
        let more = if jobs.dead_more { "+" } else { "" };
        let text = format!("{}{more} dead job{}", jobs.dead, plural(jobs.dead));
        alerts.push(alert(
            Level::Error,
            "Jobs",
            text,
            Action::Section(Section::Admin),
        ));
    }
    if let Some(rotation) = home.keys.data.as_ref().and_then(|k| k.rotation.as_ref())
        && rotation.state == RotationState::Failed
    {
        let text = format!(
            "key rotation v{} → v{} failed",
            rotation.from_version, rotation.to_version
        );
        alerts.push(alert(
            Level::Error,
            "Keys",
            text,
            Action::Section(Section::Admin),
        ));
    }
    if let Some(report) = &state.audit.report
        && !report.ok
    {
        let text = match report.first_failed_seq {
            Some(seq) => format!("audit verification failed at entry {seq}"),
            None => "audit verification failed".to_owned(),
        };
        alerts.push(alert(Level::Error, "Audit", text, Action::AuditVerify));
    }
    install_alerts(home, &mut alerts);
    if state.activity.missed {
        alerts.push(alert(
            Level::Warning,
            "Feed",
            "some activity was missed: the feed's cursor had expired".into(),
            Action::Section(Section::Activity),
        ));
    }
    tile_alerts(home, &mut alerts);
    alerts.sort_by_key(|a| a.level != Level::Error);
    alerts
}

fn install_alerts(home: &State, alerts: &mut Vec<Alert>) {
    let Some(overview) = &home.install.data else {
        return;
    };
    let opens = Action::Section(Section::Operator);
    let unready = overview.shards.unready;
    if unready > 0 {
        let text = format!("{unready} shard{} not ready", plural(unready));
        alerts.push(alert(Level::Warning, "Install", text, opens));
    }
    for failed in &overview.shards_failed {
        let text = format!("shard {} did not answer ({})", failed.shard, failed.reason);
        alerts.push(alert(Level::Warning, "Install", text, opens));
    }
}

/// A tile whose refresh fails says so here too, and `Enter` retries it.
fn tile_alerts(home: &State, alerts: &mut Vec<Alert>) {
    let errors = [
        (TileId::Recent, &home.recent.error),
        (TileId::Jobs, &home.jobs.error),
        (TileId::Keys, &home.keys.error),
        (TileId::Install, &home.install.error),
    ];
    for (tile, error) in errors {
        let Some(error) = error else { continue };
        let text = format!("{}: {error}", tile.title());
        alerts.push(alert(
            Level::Warning,
            tile.title(),
            text,
            Action::RefreshNow,
        ));
    }
}

fn plural(n: u64) -> &'static str {
    if n == 1 { "" } else { "s" }
}

// --- View -----------------------------------------------------------------------------------

/// Node keys of the dashboard, from [`ScreenId::key_base`].
mod keys {
    pub const TOP: u64 = 1;
    pub const TILES: u64 = 2;
    pub const RECENT: u64 = 10;
    pub const ACTIVITY: u64 = 60;
    pub const THROUGHPUT: u64 = 110;
    pub const JOBS: u64 = 160;
    pub const KEYS: u64 = 210;
    pub const INSTALL: u64 = 260;
    pub const ALERTS: u64 = 310;
    /// One key per alert row from here: a click on it opens the alert.
    pub const ALERT_ROWS: u64 = 400;
}

/// The action a click on node `key` asks for, if it is an alert row.
pub fn clicked(state: &crate::State, key: u64) -> Option<Action> {
    let base = ScreenId::Home.key_base() + keys::ALERT_ROWS;
    let index = usize::try_from(key.checked_sub(base)?).ok()?;
    alerts(state).get(index).map(|a| a.opens)
}

pub fn view(state: &crate::State, p: &Palette, width: u16) -> Node {
    let base = ScreenId::Home.key_base();
    let home = &state.home;
    let caps = &state.caps;
    let wide = width >= 100;
    let mut admin = Vec::new();
    let admin_tiles: [(Need, TileView); 3] =
        [(JOBS, jobs_tile), (KEYS, keys_tile), (INSTALL, install)];
    for (need, draw) in admin_tiles {
        match caps.offer(Some(need)) {
            Offer::Shown => admin.push(draw(home, p, base)),
            Offer::Disabled => admin.push(locked(need, p, base)),
            Offer::Hidden => {}
        }
    }
    let alerts = alert_panel(state, p, base);
    let recent = recent(home, p, base).class("tile");
    if wide {
        let mut tiles = vec![throughput(home, p, base)];
        tiles.extend(admin);
        let activity = activity(state, p, base).class("tile");
        let middle = Node::row(base + keys::TOP, vec![recent, activity]).class("home-middle");
        return Node::column(base, vec![tile_row(tiles, base), middle, alerts]).identified("home");
    }
    // Narrow: at most three tiles, the admin ones first, then the transfers and the feed.
    let mut tiles = admin;
    tiles.push(throughput(home, p, base));
    tiles.push(activity_compact(state, p, base));
    tiles.truncate(3);
    let body = vec![tile_row(tiles, base), alerts, recent.class("home-recent")];
    Node::column(base, body).identified("home")
}

fn tile_row(tiles: Vec<Node>, base: u64) -> Node {
    let tiles = tiles.into_iter().map(|t| t.class("tile")).collect();
    Node::row(base + keys::TILES, tiles).class("tile-row")
}

/// An error in a few words, for a tile's first line.
fn short_error(error: &RemoteError) -> String {
    match error {
        RemoteError::Unavailable { .. } => "service unavailable".into(),
        RemoteError::RateLimited { .. } => "too many requests".into(),
        RemoteError::Unreachable { .. } => "server unreachable".into(),
        RemoteError::Forbidden { .. } => "permission denied".into(),
        RemoteError::NotFound => "not available on this server".into(),
        other => other.to_string(),
    }
}

/// Draws one tile from Home's state.
type TileView = fn(&State, &Palette, u64) -> Node;

fn locked(need: Need, p: &Palette, base: u64) -> Node {
    let (title, key) = match need {
        n if n == JOBS => ("Jobs", keys::JOBS),
        n if n == KEYS => ("Keys", keys::KEYS),
        _ => ("Install", keys::INSTALL),
    };
    let key = base + key;
    panel(
        key,
        title,
        vec![
            line(key + 1, vec![strong("Locked", p.warning)]),
            crate::ui::para(key + 2, vec![span(ADMIN_SIGN_IN_HINT, p.muted)]),
        ],
        p,
    )
}

/// A tile's body: its data, a skeleton until the first answer, its error above the data.
fn tile_body<T>(
    tile: &Tile<T>,
    key: u64,
    p: &Palette,
    rows: usize,
    show: impl FnOnce(&T) -> Vec<Node>,
) -> Vec<Node> {
    let mut out = Vec::new();
    if let Some(error) = &tile.error {
        let hint = if tile.poller.stopped() {
            "Ctrl+r retries"
        } else {
            "retrying"
        };
        out.push(line(
            key + 40,
            vec![span(
                format!("! {} · {hint}", short_error(error)),
                p.warning,
            )],
        ));
    }
    match &tile.data {
        Some(data) => out.extend(show(data)),
        None if tile.error.is_none() => out.extend(skeleton(key + 20, rows, p)),
        None => {}
    }
    out
}

fn recent(home: &State, p: &Palette, base: u64) -> Node {
    let key = base + keys::RECENT;
    let body = tile_body(&home.recent, key, p, 4, |files| {
        if files.is_empty() {
            return vec![line(
                key + 1,
                vec![span("No files changed in the last 7 days.", p.muted)],
            )];
        }
        files
            .iter()
            .take(RECENT)
            .zip(1..)
            .map(|(file, row)| {
                line(
                    key + row,
                    vec![
                        span(format!("{} ", glyph(file)), kind_color(&file.name, p)),
                        span(format!("{:<28}", clip(&file.name, 28)), p.text),
                        span(
                            format!("{:>10}  ", crate::screens::search::human_size(file.size)),
                            p.muted,
                        ),
                        span(crate::screens::search::timestamp(file.modified), p.muted),
                    ],
                )
            })
            .collect()
    });
    panel(key, "Recent files", body, p)
}

fn glyph(file: &SearchHit) -> &'static str {
    match file.kind {
        EntryKind::Folder => "▸",
        _ => "■",
    }
}

/// The web app's file-type colors, by extension.
fn kind_color(name: &str, p: &Palette) -> Rgb {
    let extension = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    match extension.as_deref() {
        Some("pdf") => p.danger,
        Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "svg") => p.success,
        Some("md" | "txt" | "doc" | "docx" | "odt") => p.info,
        Some("rs" | "py" | "ts" | "js" | "go" | "toml" | "json" | "yaml") => p.accent,
        Some("zip" | "tar" | "gz" | "xz") => p.warning,
        _ => p.muted,
    }
}

fn clip(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(width - 1).collect();
    out.push('…');
    out
}

fn sparkline(key: u64, values: &[u64], color: Rgb, rows: u16) -> Node {
    let style = TextStyle {
        foreground: Some(color.color()),
        ..TextStyle::default()
    };
    let samples = values
        .iter()
        .map(|v| SparklineSample {
            value: Some(i64::try_from(*v).unwrap_or(i64::MAX)),
            style,
            ..SparklineSample::default()
        })
        .collect();
    let max = values.iter().copied().max().unwrap_or(0).max(1);
    Node::sparkline(
        key,
        Sparkline {
            samples,
            columns: u16::try_from(BUCKETS).unwrap_or(u16::MAX),
            rows,
            bounds: Some((0, i64::try_from(max).unwrap_or(i64::MAX))),
            absent_symbol: ' ',
            // One row: empty buckets show a baseline instead of nothing.
            symbols: if rows == 1 {
                ['▁', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█']
            } else {
                Sparkline::default().symbols
            },
            ..Sparkline::default()
        },
    )
}

/// The feed in a tile: the hour's count and a one-row sparkline.
fn activity_compact(state: &crate::State, p: &Palette, base: u64) -> Node {
    let key = base + keys::ACTIVITY;
    let samples = state.home.events.samples(state.home.now);
    let total: u64 = samples.iter().sum();
    let body = vec![
        line(
            key + 1,
            vec![
                strong(count(total), p.text),
                span(" events · 60 min", p.muted),
            ],
        ),
        sparkline(key + 2, &samples, p.accent, 1),
    ];
    panel(key, "Activity", body, p)
}

fn activity(state: &crate::State, p: &Palette, base: u64) -> Node {
    let events = 8;
    let key = base + keys::ACTIVITY;
    let home = &state.home;
    let samples = home.events.samples(home.now);
    let total: u64 = samples.iter().sum();
    let peak = samples.iter().copied().max().unwrap_or(0);
    let mut body = vec![
        line(
            key + 1,
            vec![
                strong(count(total), p.text),
                span(" events in the last hour · peak ", p.muted),
                strong(count(peak), p.text),
                span("/min", p.muted),
            ],
        ),
        sparkline(key + 2, &samples, p.accent, 6),
        line(
            key + 3,
            vec![span(
                format!("{:<width$}now", "60 min ago", width = BUCKETS - 3),
                p.muted,
            )],
        ),
    ];
    for (event, row) in state.activity.events.iter().take(events).zip(4..) {
        let name = event.name.as_deref().unwrap_or("-");
        body.push(line(
            key + row,
            vec![
                span(
                    format!("{} ", crate::screens::search::timestamp(event.at)),
                    p.muted,
                ),
                span(
                    format!("{:<16}", clip(&event_label(&event.kind), 16)),
                    p.info,
                ),
                span(clip(name, 40), p.text),
            ],
        ));
    }
    panel(key, "Activity · 60 min", body, p)
}

/// `file_request.upload_received` reads `upload received`, `file.created` reads `created`.
fn event_label(kind: &str) -> String {
    let short = kind.rsplit('.').next().unwrap_or(kind);
    short.replace('_', " ")
}

fn throughput(home: &State, p: &Palette, base: u64) -> Node {
    let key = base + keys::THROUGHPUT;
    let up = home.up.samples(home.now);
    let down = home.down.samples(home.now);
    let per_second =
        |series: &Series| series.recent(home.now, 1) / THROUGHPUT_BUCKET.as_secs().max(1);
    let body = vec![
        line(
            key + 1,
            vec![
                strong("↑ ", p.accent),
                span(format!("{:<12}", rate(per_second(&home.up))), p.text),
                strong("↓ ", p.info),
                span(rate(per_second(&home.down)), p.text),
            ],
        ),
        Node::row(
            key + 4,
            vec![
                line(key + 5, vec![span("up   ", p.muted)]).class("spark-label"),
                sparkline(key + 2, &up, p.accent, 1),
            ],
        ),
        Node::row(
            key + 6,
            vec![
                line(key + 7, vec![span("down ", p.muted)]).class("spark-label"),
                sparkline(key + 3, &down, p.info, 1),
            ],
        ),
    ];
    panel(key, "Throughput · 5 min", body, p)
}

fn jobs_tile(home: &State, p: &Palette, base: u64) -> Node {
    let key = base + keys::JOBS;
    let body = tile_body(&home.jobs, key, p, 2, |jobs| {
        let dead_color = if jobs.dead > 0 { p.danger } else { p.success };
        let more = if jobs.dead_more { "+" } else { "" };
        let mark = if jobs.dead > 0 { "! " } else { "✓ " };
        let mut lines = vec![line(
            key + 1,
            vec![
                strong(format!("{mark}{}{more}", jobs.dead), dead_color),
                span(" dead", p.muted),
            ],
        )];
        let oldest = jobs
            .oldest_queued
            .map(|d| format!(" · oldest {}", age(d.as_secs())))
            .unwrap_or_default();
        lines.push(line(
            key + 2,
            vec![
                strong(count(jobs.queued), p.text),
                span(format!(" queued{oldest}"), p.muted),
            ],
        ));
        lines
    });
    panel(key, "Jobs", body, p)
}

fn keys_tile(home: &State, p: &Palette, base: u64) -> Node {
    let key = base + keys::KEYS;
    let body = tile_body(&home.keys, key, p, 2, |keys| {
        let mut lines = vec![line(
            key + 1,
            vec![
                strong(format!("KEK v{}", keys.active_version), p.text),
                span(format!(" · {}", keys.cipher), p.muted),
            ],
        )];
        if let Some(rotation) = &keys.rotation {
            let (mark, color, what) = match rotation.state {
                RotationState::Running => ("◐ ", p.info, "rotating"),
                RotationState::Completed => ("✓ ", p.success, "rotated"),
                RotationState::Failed => ("! ", p.danger, "rotation failed"),
            };
            lines.push(line(
                key + 2,
                vec![
                    strong(format!("{mark}{what}"), color),
                    span(
                        format!(
                            " v{}→v{} · {} DEKs",
                            rotation.from_version,
                            rotation.to_version,
                            count(rotation.rewrapped)
                        ),
                        p.muted,
                    ),
                ],
            ));
        }
        lines
    });
    panel(key, "Keys", body, p)
}

fn install(home: &State, p: &Palette, base: u64) -> Node {
    let key = base + keys::INSTALL;
    let body = tile_body(&home.install, key, p, 3, |o| {
        let shards = o.shards.active + o.shards.draining;
        let mut dots = vec![];
        for ready in 0..shards {
            let (dot, color) = if ready < o.shards.ready {
                ("●", p.success)
            } else {
                ("○", p.danger)
            };
            dots.push(span(dot, color));
        }
        dots.push(span(
            format!(" {}/{shards} shards ready", o.shards.ready),
            p.muted,
        ));
        let mut lines = vec![
            line(key + 1, dots),
            line(
                key + 2,
                vec![
                    strong(count(o.tenants.active), p.text),
                    span(format!(" tenants · {} moving", o.tenants.moving), p.muted),
                ],
            ),
            line(
                key + 4,
                vec![
                    strong(count(o.jobs.queued), p.text),
                    span(" queued · ", p.muted),
                    strong(
                        count(o.jobs.dead),
                        if o.jobs.dead > 0 { p.danger } else { p.text },
                    ),
                    span(" dead jobs", p.muted),
                ],
            ),
        ];
        if let Some(quota) = o.usage.quota_bytes {
            let (full, empty) = meter(o.usage.bytes, quota, 14);
            let percent = o.usage.bytes.saturating_mul(100) / quota.max(1);
            lines.push(line(
                key + 3,
                vec![
                    span(full, p.accent),
                    span(empty, p.border),
                    span(format!(" {percent}% of quota"), p.muted),
                ],
            ));
        }
        lines
    });
    panel(key, "Install", body, p)
}

fn alert_panel(state: &crate::State, p: &Palette, base: u64) -> Node {
    let key = base + keys::ALERTS;
    let alerts = alerts(state);
    let cursor = state.home.cursor.min(alerts.len().saturating_sub(1));
    let rows = if alerts.is_empty() {
        vec![line(
            key + 1,
            vec![span("✓ ", p.success), span("All clear.", p.muted)],
        )]
    } else {
        alerts
            .iter()
            .enumerate()
            .map(|(index, a)| {
                alert_row(
                    a,
                    index == cursor,
                    p,
                    base + keys::ALERT_ROWS + index as u64,
                )
            })
            .collect()
    };
    let title = if alerts.is_empty() {
        "Alerts".to_owned()
    } else {
        format!("Alerts · {}", alerts.len())
    };
    let node = panel(key, &title, rows, p).class("home-alerts");
    if alerts.iter().any(|a| a.level == Level::Error) {
        node.class("panel-alert")
    } else {
        node
    }
}

fn alert_row(alert: &Alert, selected: bool, p: &Palette, key: u64) -> Node {
    let (mark, color) = match alert.level {
        Level::Error => ("✖ ", p.danger),
        Level::Warning => ("▲ ", p.warning),
        Level::Info => ("● ", p.info),
    };
    let pointer = if selected { "› " } else { "  " };
    let node = line(
        key,
        vec![
            strong(pointer, p.accent),
            strong(mark, color),
            strong(format!("{:<10}", alert.source), p.text),
            span(alert.text.clone(), p.text),
            span("  ⏎ open", p.muted),
        ],
    );
    if selected {
        node.class("selected")
    } else {
        node
    }
}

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
    fn a_member_loads_only_recent_files_and_an_admin_every_tile() {
        let queue = queue::State::default();
        let member = Capabilities::default();
        let mut home = State::default();
        assert_eq!(
            loads(&tick(&mut home, S, context(&member, &queue))),
            [TileId::Recent]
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
        assert_eq!(cmds.len(), 4);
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
    fn a_running_rotation_polls_keys_faster() {
        let mut home = State::default();
        let keys = crate::remote::admin::types::KeysHealth {
            rotation: Some(crate::remote::admin::types::Rotation {
                from_version: 1,
                to_version: 2,
                state: RotationState::Running,
                rewrapped: 3,
            }),
            ..Default::default()
        };
        store(&mut home, Loaded::Keys(keys));
        assert_eq!(home.keys.poller.interval(), 10 * S);
    }
}
