//! Home's view: the tile grid and the alerts panel, a pure function of the state.

use termite::{Node, Sparkline, SparklineSample, TextStyle};

use super::{
    Alert, BUCKETS, INSTALL, JOBS, KEYS, RECENT, Series, State, THROUGHPUT_BUCKET, Tile, alerts,
};
use crate::caps::{ADMIN_SIGN_IN_HINT, Need, Offer};
use crate::keys::Action;
use crate::remote::admin::types::RotationState;
use crate::remote::{EntryKind, RemoteError, SearchHit, StorageUsage};
use crate::screens::ScreenId;
use crate::state::Level;
use crate::theme::{Palette, Rgb};
use crate::ui::{age, count, line, meter, panel, rate, skeleton, span, strong};

/// Node keys of the dashboard, from [`ScreenId::key_base`].
mod keys {
    pub const TOP: u64 = 1;
    pub const TILES: u64 = 2;
    pub const LEFT: u64 = 3;
    pub const RECENT: u64 = 10;
    pub const ACTIVITY: u64 = 60;
    pub const THROUGHPUT: u64 = 110;
    pub const JOBS: u64 = 160;
    pub const KEYS: u64 = 210;
    pub const INSTALL: u64 = 260;
    pub const ALERTS: u64 = 310;
    /// One key per alert row from here: a click on it opens the alert.
    pub const ALERT_ROWS: u64 = 400;
    pub const USAGE: u64 = 600;
}

/// The Jobs tile's title: it counts this organization's jobs, the Install tile the install's.
const JOBS_TITLE: &str = "Jobs · this organization";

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
    let recent = recent(home, p, base).class("home-recent");
    let storage = usage_tile(home, p, base);
    if wide {
        let mut tiles = vec![throughput(home, p, base)];
        tiles.extend(admin);
        let activity = activity(state, p, base).class("tile");
        // Storage sits over the recent files, so the tile row keeps its width for the admin tiles.
        let left = vec![storage.class("home-storage"), recent];
        let left = Node::column(base + keys::LEFT, left).class("tile");
        let middle = Node::row(base + keys::TOP, vec![left, activity]).class("home-middle");
        return Node::column(base, vec![tile_row(tiles, base), middle, alerts]).identified("home");
    }
    // Narrow: at most three tiles: storage (everyone's), the admin ones, then the transfers
    // and the feed.
    let mut tiles = vec![storage];
    tiles.extend(admin);
    tiles.push(throughput(home, p, base));
    tiles.push(activity_compact(state, p, base));
    tiles.truncate(3);
    let body = vec![tile_row(tiles, base), alerts, recent];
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
        n if n == JOBS => (JOBS_TITLE, keys::JOBS),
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

/// Throughput buckets drawn per sparkline column: 20 columns of 15 s show the whole 5 minutes
/// in a quarter-width tile, where 60 columns would show only the newest.
const THROUGHPUT_PER_COLUMN: usize = 3;

/// `values` summed `per` at a time, oldest first.
fn coarser(values: &[u64], per: usize) -> Vec<u64> {
    values.chunks(per.max(1)).map(|c| c.iter().sum()).collect()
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
            columns: u16::try_from(values.len()).unwrap_or(u16::MAX),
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
    let up = coarser(&home.up.samples(home.now), THROUGHPUT_PER_COLUMN);
    let down = coarser(&home.down.samples(home.now), THROUGHPUT_PER_COLUMN);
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

/// The organization's used bytes against its limit, in the color of its level, and the
/// caller's cap when one is set.
fn usage_tile(home: &State, p: &Palette, base: u64) -> Node {
    let key = base + keys::USAGE;
    let body = tile_body(&home.usage, key, p, 2, |usage| usage_lines(usage, key, p));
    panel(key, "Storage", body, p)
}

fn usage_lines(usage: &StorageUsage, key: u64, p: &Palette) -> Vec<Node> {
    let tenant = usage.tenant;
    let color = level_color(tenant.level, p);
    let plan = usage
        .plan
        .as_deref()
        .map_or_else(String::new, |plan| format!(" · plan {plan}"));
    let mut lines = vec![line(
        key + 1,
        vec![
            strong(human_size(tenant.used), p.text),
            span(format!(" stored{plan}"), p.muted),
        ],
    )];
    lines.push(match (tenant.limit, tenant.percent()) {
        (Some(limit), Some(percent)) => {
            let (full, empty) = meter(tenant.used, limit, 14);
            line(
                key + 2,
                vec![
                    span(full, color),
                    span(empty, p.border),
                    span(format!(" {percent}% of {}", human_size(limit)), p.muted),
                ],
            )
        }
        _ => line(key + 2, vec![span("no limit", p.muted)]),
    });
    if let Some(state) = level_state(tenant.level) {
        lines.push(line(key + 3, vec![strong(state, color)]));
    }
    if usage.caller.limit.is_some() {
        lines.push(line(
            key + 4,
            vec![
                span("you  ", p.muted),
                span(usage.caller.text(), level_color(usage.caller.level, p)),
            ],
        ));
    }
    lines
}

/// What a level means, from the first warning level up.
fn level_state(level: u8) -> Option<&'static str> {
    match level {
        100.. => Some("! Exceeded · uploads are refused"),
        80..=99 => Some("▲ Nearly full"),
        _ => None,
    }
}

fn level_color(level: u8, p: &Palette) -> Rgb {
    match level {
        100.. => p.danger,
        80..=99 => p.warning,
        _ => p.accent,
    }
}

fn human_size(bytes: u64) -> String {
    crate::screens::browser::human_size(bytes)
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
        // Past one page the oldest listed job is a lower bound of the backlog's age.
        let at_least = if jobs.queued_more { "≥ " } else { "" };
        let oldest = jobs
            .oldest_queued
            .map(|d| format!(" · oldest {at_least}{}", age(d.as_secs())))
            .unwrap_or_default();
        let queued_more = if jobs.queued_more { "+" } else { "" };
        lines.push(line(
            key + 2,
            vec![
                strong(format!("{}{queued_more}", count(jobs.queued)), p.text),
                span(format!(" queued{oldest}"), p.muted),
            ],
        ));
        lines
    });
    // The tenant's own queue; the Install tile counts the whole install's.
    panel(key, JOBS_TITLE, body, p)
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
                    span(" dead (install)", p.muted),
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

    #[test]
    fn throughput_columns_cover_the_whole_window() {
        let values: Vec<u64> = (1..=BUCKETS as u64).collect();
        let columns = coarser(&values, THROUGHPUT_PER_COLUMN);
        assert_eq!(columns.len(), BUCKETS / THROUGHPUT_PER_COLUMN);
        assert_eq!(columns[0], 1 + 2 + 3);
        assert_eq!(columns.iter().sum::<u64>(), values.iter().sum::<u64>());
    }
}
