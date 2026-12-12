//! Operator → Shards (task D.3): one card per registered shard, in a grid: its readiness dot
//! and the probe's reason, its state, whether it accepts tenants, its weight and its tenant
//! count. Readiness is the answering node's own probe; a shard the node does not serve has no
//! dot colour of its own.

use termite::Node;

use super::live::Live;
use super::parts::{Frame, status};
use crate::remote::operator::types::{Shard, ShardList};
use crate::theme::Palette;
use crate::ui::{count, line, meter, panel, span, strong};

/// The narrowest card.
const CARD: u16 = 30;

/// What an empty shard list means: the node has no shard catalog.
pub const NO_SHARDS: &str =
    "No shards configured: this node runs unsharded (database.shards.* is not set).";

pub fn view(live: &Live<ShardList>, base: u64, f: &Frame<'_>) -> Node {
    let p = f.p;
    let mut rows = vec![status(base + 1, "Shards", live, |s| s.generated_at, f)];
    let Some(list) = &live.data else {
        return Node::column(base, rows);
    };
    if list.shards.is_empty() {
        rows.push(line(base + 3, vec![span(NO_SHARDS, p.muted)]));
        return Node::column(base, rows);
    }
    let per_row = usize::from((f.width / CARD).max(1));
    let weight = list
        .shards
        .iter()
        .map(|s| u64::from(s.weight))
        .max()
        .unwrap_or(0);
    let tenants: u64 = list.shards.iter().map(|s| s.tenants).sum();
    let cards: Vec<Node> = (0..)
        .zip(&list.shards)
        .map(|(index, shard)| card(shard, base + 100 + index * 10, (weight, tenants), p))
        .collect();
    for (row, chunk) in (0..).zip(cards.chunks(per_row)) {
        let mut cells: Vec<Node> = chunk.iter().cloned().map(|c| c.class("tile")).collect();
        for pad in cells.len()..per_row {
            cells.push(Node::label(base + 90 + pad as u64, "").class("tile"));
        }
        rows.push(Node::row(base + 10 + row, cells).class("tile-row"));
    }
    rows.push(line(
        base + 2,
        vec![
            span("● ready  ", p.success),
            span("○ unready  ", p.danger),
            span("◌ not served by this node", p.muted),
            span("  · readiness is this node's probe", p.muted),
        ],
    ));
    Node::column(base, rows)
}

/// One shard; `(weight, tenants)` are the largest weight and all shards' tenants, which the
/// meters are drawn against.
fn card(shard: &Shard, key: u64, (weight, tenants): (u64, u64), p: &Palette) -> Node {
    let readiness = match (shard.ready, shard.reason.as_deref()) {
        (Some(true), _) => vec![strong("● ready", p.success)],
        (Some(false), reason) => vec![
            strong("○ unready", p.danger),
            span(format!(" · {}", reason.unwrap_or("probe failed")), p.danger),
        ],
        (None, _) => vec![span("◌ not served here", p.muted)],
    };
    let state_color = match shard.state.as_str() {
        "active" => p.success,
        "draining" => p.warning,
        _ => p.muted,
    };
    let accepts = if shard.accepts_tenants {
        span(" · accepts tenants", p.muted)
    } else {
        span(" · no new tenants", p.warning)
    };
    let bar = |part: u64, whole: u64| {
        let (full, empty) = meter(part, whole, 10);
        vec![span(full, p.accent), span(empty, p.border)]
    };
    let mut weight_line = vec![span(format!("weight {:>4} ", shard.weight), p.muted)];
    weight_line.extend(bar(u64::from(shard.weight), weight));
    let mut tenant_line = vec![span(
        format!("tenants {:>3} ", count(shard.tenants)),
        p.muted,
    )];
    tenant_line.extend(bar(shard.tenants, tenants));
    let rows = vec![
        line(key + 1, readiness),
        line(
            key + 2,
            vec![strong(shard.state.as_str(), state_color), accepts],
        ),
        line(key + 3, weight_line),
        line(key + 4, tenant_line),
    ];
    panel(key, &shard.id, rows, p)
}
