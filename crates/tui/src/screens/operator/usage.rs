//! Operator → Usage (task D.6): stored bytes per shard as a bar chart, and the largest tenants.
//! A shard the report could not reach is drawn as a grey hatched stub on the baseline (its
//! height carries no value), labelled ✕, with the reason in the legend, and the total says it
//! leaves that shard out (K18): its figures are unknown, not zero.

use termite::{
    ChartAlignment, ChartAxis, ChartDataset, ChartDatasetKind, ChartPresentation, MarkerMode, Node,
    RichText, TextStyle,
};

use super::live::Live;
use super::parts::{Frame, cell, excluding, failed_line, gauge, header, right, row, size, status};
use crate::remote::operator::types::{ShardFailed, ShardUsage, UsageReport};
use crate::theme::{Palette, Rgb};
use crate::ui::{count, line, panel, span, strong};

/// Half the width of a bar, in units of the x axis (one unit per shard).
const HALF_BAR: f64 = 0.28;
/// A failed shard's marker: a hatched stub on the baseline, the same for every failed shard,
/// so its height carries no value.
const UNAVAILABLE_HEIGHT: f64 = 0.02;

pub fn view(live: &Live<UsageReport>, base: u64, f: &Frame<'_>) -> Node {
    let mut rows = vec![status(base + 1, "Usage", live, |u| u.generated_at, f)];
    let Some(usage) = &live.data else {
        return Node::column(base, rows);
    };
    rows.extend(failed_line(base + 4, &usage.shards_failed, f));
    rows.push(total(usage, base + 2, f.p));
    let chart = chart_panel(usage, base + 10, f);
    let top = top_panel(usage, base + 100, f);
    if f.wide() {
        let panels = vec![chart.class("tile"), top.class("tile")];
        rows.push(Node::row(base + 3, panels).class("fill"));
    } else {
        rows.push(chart);
        rows.push(top.class("fill"));
    }
    Node::column(base, rows)
}

/// What the shards that answered store, marked with the shards the total leaves out.
fn total(usage: &UsageReport, key: u64, p: &Palette) -> Node {
    let bytes: u64 = usage.shards.iter().map(|s| s.bytes).sum();
    let blobs: u64 = usage.shards.iter().map(|s| s.blobs).sum();
    let names: Vec<&str> = usage.shards.iter().map(|s| s.shard.as_str()).collect();
    let mut spans = vec![
        span("Total ", p.muted),
        strong(size(bytes), p.text),
        span(
            format!(" · {} blobs across {}", count(blobs), names.join(", ")),
            p.muted,
        ),
    ];
    let excluded = excluding(&usage.shards_failed);
    if !excluded.is_empty() {
        spans.push(span(format!(" · {excluded}"), p.warning));
    }
    line(key, spans)
}

fn style(color: Rgb) -> TextStyle {
    TextStyle {
        foreground: Some(color.color()),
        ..TextStyle::default()
    }
}

/// A bar at `x` up to `y`: enough points across its width to fill every column.
fn bar(x: f64, y: f64) -> Vec<(f64, f64)> {
    (0..=28)
        .map(|step| (x - HALF_BAR + f64::from(step) * HALF_BAR / 14.0, y))
        .collect()
}

/// One bar per shard, in the order answered then failed.
fn chart_panel(usage: &UsageReport, key: u64, f: &Frame<'_>) -> Node {
    let p = f.p;
    let failed = &usage.shards_failed;
    let shards = usage.shards.len() + failed.len();
    let largest = usage
        .shards
        .iter()
        .map(|s| s.bytes)
        .max()
        .unwrap_or(0)
        .max(1);
    #[expect(clippy::cast_precision_loss, reason = "a chart's scale, not an amount")]
    let top = largest as f64 * 1.15;
    let mut chart =
        ChartPresentation::new(rows(f), x_axis(usage, p), y_axis(top, p)).without_legend();
    for (x, shard) in (1_u32..).zip(&usage.shards) {
        chart = chart.with_dataset(answered(shard, f64::from(x), p));
    }
    for (x, _) in (u32::try_from(usage.shards.len()).unwrap_or(0) + 1..).zip(failed) {
        let points = bar(f64::from(x), top * UNAVAILABLE_HEIGHT);
        let hatched = ChartDataset::new(ChartDatasetKind::Bar, points)
            .with_style(style(p.border_strong))
            .with_marker(MarkerMode::Custom('░'));
        chart = chart.with_dataset(hatched);
    }
    let legend = legend(&usage.shards, failed, key + 2, p);
    let title = format!("Bytes per shard ({shards})");
    panel(
        key,
        &title,
        vec![Node::chart_presentation(key + 1, chart), legend],
        p,
    )
}

/// Rows of the chart: most of the page, at least enough for the axes and a bar.
fn rows(f: &Frame<'_>) -> u16 {
    if f.wide() {
        f.height.saturating_sub(9).clamp(6, 18)
    } else {
        f.height.saturating_sub(12).clamp(5, 12)
    }
}

fn answered(shard: &ShardUsage, x: f64, p: &Palette) -> ChartDataset {
    #[expect(clippy::cast_precision_loss, reason = "a bar's height, not an amount")]
    let bytes = shard.bytes as f64;
    ChartDataset::new(ChartDatasetKind::Bar, bar(x, bytes))
        .with_style(style(p.accent))
        .with_marker(MarkerMode::Custom('█'))
}

/// Shard names under their bars; a failed shard's is marked.
fn x_axis(usage: &UsageReport, p: &Palette) -> ChartAxis {
    let answered = usage.shards.iter().map(|s| s.shard.clone());
    let failed = usage.shards_failed.iter().map(|s| format!("{} ✕", s.shard));
    let names: Vec<String> = answered.chain(failed).collect();
    let mut ticks = vec![String::new()];
    ticks.extend(names.iter().cloned());
    ticks.push(String::new());
    #[expect(clippy::cast_precision_loss, reason = "a handful of shards")]
    let max = names.len() as f64 + 1.0;
    ChartAxis::new(0.0, max)
        .with_ticks(ticks.into_iter().map(RichText::plain))
        .with_alignment(ChartAlignment::Center)
        .with_style(style(p.muted))
}

fn y_axis(top: f64, p: &Palette) -> ChartAxis {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "tick labels of a positive scale"
    )]
    let label = |share: f64| format!("{:>10}", size((top * share) as u64));
    let ticks = [0.0, 0.25, 0.5, 0.75, 1.0].map(|share| RichText::plain(label(share)));
    ChartAxis::new(0.0, top)
        .with_ticks(ticks)
        .with_alignment(ChartAlignment::End)
        .with_style(style(p.muted))
}

fn legend(shards: &[ShardUsage], failed: &[ShardFailed], key: u64, p: &Palette) -> Node {
    let mut lines = Vec::new();
    for (shard, key) in shards.iter().zip(key + 1..) {
        let spans = vec![
            span("█ ", p.accent),
            strong(format!("{:<4}", shard.shard), p.text),
            span(
                format!("{} · {} tenants", size(shard.bytes), count(shard.tenants)),
                p.muted,
            ),
        ];
        lines.push(line(key, spans));
    }
    for (shard, key) in failed.iter().zip(key + 500..) {
        let spans = vec![
            span("░ ", p.border_strong),
            strong(format!("{:<4}", shard.shard), p.muted),
            span(format!("unavailable ({})", shard.reason), p.muted),
        ];
        lines.push(line(key, spans));
    }
    Node::column(key, lines)
}

/// The largest tenants, with their quota use.
fn top_panel(usage: &UsageReport, key: u64, f: &Frame<'_>) -> Node {
    let p = f.p;
    let columns = [("ORG", 9), ("SHARD", 5), ("SIZE", 11), ("QUOTA", 13)];
    let mut rows = vec![header(key + 1, &columns, f)];
    for (tenant, row_key) in usage.top.iter().zip(key + 10..) {
        let mut cells = vec![
            strong(cell(&tenant.org_id, 9) + " ", p.text),
            span(cell(&tenant.shard, 5) + " ", p.muted),
            span(right(&size(tenant.bytes), 11) + " ", p.text),
        ];
        match tenant.quota_bytes {
            Some(quota) => cells.extend(gauge(tenant.bytes, quota, 8, f)),
            None => cells.push(span("no quota", p.muted)),
        }
        rows.push(row(row_key, cells, false, f));
    }
    let title = format!("Largest tenants (top {})", usage.top.len());
    panel(key, &title, rows, p)
}
