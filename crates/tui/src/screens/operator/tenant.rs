//! The tenant modal (task D.4), over Operator → Tenants: one tenant's placement, size, audit
//! state and moves. When its shard did not answer, the size and the audit state say so instead
//! of showing zeros. `Esc` closes it.

use termite::{Node, TextSpan};

use super::live::Live;
use super::parts::{Frame, date_time, gauge, progress, short_error, size, status, track};
use crate::remote::operator::types::{AuditState, TenantDetail};
use crate::theme::Palette;
use crate::ui::{line, panel, span, strong};

pub fn view(live: &Live<TenantDetail>, base: u64, f: &Frame<'_>) -> Node {
    let title = live.data.as_ref().map_or("Tenant", |t| t.org_id.as_str());
    let mut rows = vec![status(base + 1, title, live, |t| t.generated_at, f)];
    match &live.data {
        Some(tenant) => rows.extend(body(tenant, base, f)),
        None => {
            if let Some(error) = &live.error {
                let text = format!("This tenant could not be shown: {}.", short_error(error));
                rows.push(line(base + 2, vec![span(text, f.p.danger)]));
            }
        }
    }
    rows.push(line(base + 90, vec![span("Esc closes", f.p.muted)]));
    panel(base, "Tenant", rows, f.p)
}

fn body(t: &TenantDetail, base: u64, f: &Frame<'_>) -> Vec<Node> {
    let p = f.p;
    let failed = t.shards_failed.iter().find(|s| s.shard == t.shard);
    let unavailable = |what: &str| {
        let why = failed.map_or_else(String::new, |s| {
            format!(": shard {} did not answer ({})", s.shard, s.reason)
        });
        vec![span(format!("{what} unavailable{why}"), p.muted)]
    };
    let mut rows = vec![
        field(
            base + 2,
            "Tenant",
            vec![span(t.tenant_id.to_string(), p.text)],
            p,
        ),
        field(
            base + 3,
            "Placement",
            vec![
                strong(t.shard.as_str(), p.text),
                span(format!(" · epoch {} · {}", t.epoch, t.state), p.muted),
                span(format!(" · objects under t/{}/", t.short_id), p.muted),
            ],
            p,
        ),
    ];
    let storage = match t.bytes {
        Some(bytes) => storage(bytes, t, f),
        None => unavailable("size"),
    };
    rows.push(field(base + 4, "Storage", storage, p));
    let audit = t
        .audit
        .as_ref()
        .map_or_else(|| unavailable("audit state"), |a| audit(a, p));
    rows.push(field(base + 5, "Audit", audit, p));
    rows.push(line(
        base + 6,
        vec![strong(format!("Moves ({})", t.moves.len()), p.text)],
    ));
    if t.moves.is_empty() {
        rows.push(line(base + 7, vec![span("  never moved", p.muted)]));
    }
    for (m, key) in t.moves.iter().zip((base + 10..).step_by(2)) {
        let route = format!("  {} {} → {}  ", m.mode, m.from, m.to);
        rows.push(line(
            key,
            vec![
                span(route, p.text),
                progress(m, p),
                span(format!("  started {}", date_time(m.started_at)), p.muted),
            ],
        ));
        let mut steps = vec![span("  ", p.muted)];
        steps.extend(track(m, p));
        rows.push(line(key + 1, steps));
    }
    rows
}

fn field(key: u64, name: &str, value: Vec<TextSpan>, p: &Palette) -> Node {
    let mut spans = vec![span(format!("{name:<11}"), p.muted)];
    spans.extend(value);
    line(key, spans)
}

fn storage(bytes: u64, t: &TenantDetail, f: &Frame<'_>) -> Vec<TextSpan> {
    let p = f.p;
    let blobs = t
        .blobs
        .map_or_else(String::new, |b| format!(" · {} blobs", crate::ui::count(b)));
    let mut spans = vec![strong(size(bytes), p.text), span(blobs, p.muted)];
    match t.quota_bytes {
        Some(quota) => {
            spans.push(span(format!(" · quota {} ", size(quota)), p.muted));
            spans.extend(gauge(bytes, quota, 12, f));
        }
        None => spans.push(span(" · no quota", p.muted)),
    }
    spans
}

fn audit(a: &AuditState, p: &Palette) -> Vec<TextSpan> {
    let head = a.head_seq.map_or("-".into(), |h| h.to_string());
    let (verdict, color) = match (a.status.as_deref(), a.failed_seq) {
        (Some("failed"), Some(seq)) => (format!("✕ failed at entry {seq}"), p.danger),
        (Some("failed"), None) => ("✕ failed".to_owned(), p.danger),
        (Some(status), _) => (format!("✓ {status}"), p.success),
        (None, _) => ("never verified".to_owned(), p.warning),
    };
    let when = a
        .verified_at
        .map_or_else(String::new, |at| format!(" on {}", date_time(at)));
    vec![
        strong(verdict, color),
        span(
            format!(" · head {head} · verified through {}{when}", a.verified_seq),
            p.muted,
        ),
    ]
}
