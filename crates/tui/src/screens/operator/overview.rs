//! Operator → Overview (task D.2): the install at a glance in six tiles (shards, tenants,
//! moves, jobs, audit, usage) and the answering node's own figures. Totals that leave out a
//! shard that did not answer say so in grey, and the shard is listed with its reason (K18).

use termite::{Node, TextSpan};

use super::live::Live;
use super::parts::{Frame, excluding, failed_line, gauge, size, status};
use crate::remote::operator::types::{Overview, TenantCounts};
use crate::theme::Palette;
use crate::ui::{age, count, line, panel, span, strong};

pub fn view(live: &Live<Overview>, base: u64, f: &Frame<'_>) -> Node {
    let mut rows = vec![status(
        base + 1,
        "Install overview",
        live,
        |o| o.generated_at,
        f,
    )];
    let Some(o) = &live.data else {
        return Node::column(base, rows);
    };
    rows.extend(failed_line(base + 2, &o.shards_failed, f));
    let tiles = |key: u64, tiles: Vec<Node>| {
        let tiles = tiles.into_iter().map(|t| t.class("tile")).collect();
        Node::row(key, tiles).class("tile-row")
    };
    rows.push(tiles(
        base + 3,
        vec![
            shards(o, base + 10, f.p),
            tenants(o.tenants, base + 20, f),
            moves(o, base + 30, f.p),
        ],
    ));
    rows.push(tiles(
        base + 4,
        vec![
            jobs(o, base + 40, f.p),
            audit(o, base + 50, f.p),
            usage(o, base + 60, f),
        ],
    ));
    rows.push(node(o, base + 5, f.p));
    Node::column(base, rows)
}

/// `excl. s3` under a total that leaves a shard out.
fn partial(o: &Overview, key: u64, p: &Palette) -> Option<Node> {
    let text = excluding(&o.shards_failed);
    (!text.is_empty()).then(|| line(key, vec![span(text, p.muted)]))
}

fn shards(o: &Overview, key: u64, p: &Palette) -> Node {
    let s = o.shards;
    let mut dots: Vec<TextSpan> = (0..s.ready).map(|_| span("● ", p.success)).collect();
    dots.extend((0..s.unready).map(|_| span("○ ", p.danger)));
    dots.push(strong(
        format!("{}/{} ready", s.ready, s.ready + s.unready),
        p.text,
    ));
    let mut rows = vec![
        line(key + 1, dots),
        line(
            key + 2,
            vec![span(
                format!(
                    "{} active · {} draining · {} retired",
                    s.active, s.draining, s.retired
                ),
                p.muted,
            )],
        ),
    ];
    for failed in o.shards_failed.iter().take(1) {
        let text = format!("◌ {}: no report ({})", failed.shard, failed.reason);
        rows.push(line(key + 3, vec![span(text, p.muted)]));
    }
    panel(key, "Shards", rows, p)
}

fn tenants(t: TenantCounts, key: u64, f: &Frame<'_>) -> Node {
    let p = f.p;
    let total = t.active + t.moving + t.provisioning;
    let width = 22_u64;
    let cells = |n: u64| {
        let share = (n * width).checked_div(total).unwrap_or(0);
        usize::try_from(share.max(u64::from(n > 0))).unwrap_or(0)
    };
    let bar = vec![
        span("█".repeat(cells(t.active)), p.success),
        span("█".repeat(cells(t.moving)), p.info),
        span("█".repeat(cells(t.provisioning)), p.warning),
    ];
    let rows = vec![
        line(
            key + 1,
            vec![strong(count(total), p.text), span(" tenants", p.muted)],
        ),
        line(key + 2, bar),
        line(
            key + 3,
            vec![
                span(format!("{} active ", t.active), p.success),
                span(format!("{} moving ", t.moving), p.info),
                span(format!("{} provisioning", t.provisioning), p.warning),
            ],
        ),
    ];
    panel(key, "Tenants", rows, p)
}

fn moves(o: &Overview, key: u64, p: &Palette) -> Node {
    let unfinished = o.moves.unfinished;
    let color = if unfinished > 0 { p.accent } else { p.success };
    let mut rows = vec![line(
        key + 1,
        vec![
            strong(count(unfinished), color),
            span(" unfinished", p.muted),
        ],
    )];
    for ((step, n), row) in o.moves.by_step.iter().take(3).zip(2..) {
        rows.push(line(
            key + row,
            vec![
                span("▶ ", p.accent),
                span(format!("{step} "), p.text),
                strong(count(*n), p.text),
            ],
        ));
    }
    panel(key, "Moves", rows, p)
}

fn jobs(o: &Overview, key: u64, p: &Palette) -> Node {
    let j = o.jobs;
    let dead = if j.dead > 0 { p.danger } else { p.success };
    let oldest = j.oldest_due.map_or_else(
        || "nothing due".to_owned(),
        |d| format!("oldest due {}", age(d.as_secs())),
    );
    let mut rows = vec![
        line(
            key + 1,
            vec![strong(count(j.queued), p.text), span(" queued", p.muted)],
        ),
        line(
            key + 2,
            vec![
                span(format!("{} running · ", count(j.running)), p.muted),
                strong(format!("{} dead", count(j.dead)), dead),
            ],
        ),
        line(key + 3, vec![span(oldest, p.muted)]),
    ];
    rows.extend(partial(o, key + 4, p));
    panel(key, "Jobs", rows, p)
}

fn audit(o: &Overview, key: u64, p: &Palette) -> Node {
    let a = o.audit;
    let failed = if a.failed > 0 {
        strong(format!("✕ {} failed", count(a.failed)), p.danger)
    } else {
        strong("✓ none failed", p.success)
    };
    let mut rows = vec![
        line(key + 1, vec![failed]),
        line(
            key + 2,
            vec![span(
                format!("{} never verified", count(a.never_verified)),
                p.warning,
            )],
        ),
    ];
    rows.extend(partial(o, key + 3, p));
    panel(key, "Audit", rows, p)
}

fn usage(o: &Overview, key: u64, f: &Frame<'_>) -> Node {
    let p = f.p;
    let u = o.usage;
    let mut rows = vec![line(
        key + 1,
        vec![
            strong(size(u.bytes), p.text),
            span(format!(" · {} blobs", count(u.blobs)), p.muted),
        ],
    )];
    if let Some(quota) = u.quota_bytes {
        let mut spans = gauge(u.bytes, quota, 12, f);
        spans.push(span(format!(" of {}", size(quota)), p.muted));
        rows.push(line(key + 2, spans));
    }
    rows.extend(partial(o, key + 3, p));
    panel(key, "Usage", rows, p)
}

/// The answering node's own figures, labelled as such (K13).
fn node(o: &Overview, key: u64, p: &Palette) -> Node {
    let n = &o.node;
    line(
        key,
        vec![
            span("node ", p.muted),
            strong(n.version.as_str(), p.text),
            span(
                format!(
                    " · {} · up since {}",
                    n.roles.join(", "),
                    super::parts::date_time(n.started_at)
                ),
                p.muted,
            ),
            span(" · ↑ ", p.accent),
            span(size(n.upload_bytes), p.text),
            span(" ↓ ", p.info),
            span(size(n.download_bytes), p.text),
            span(" · this node's figures", p.muted),
        ],
    )
}
