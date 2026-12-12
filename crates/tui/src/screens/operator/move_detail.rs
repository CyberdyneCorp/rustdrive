//! The move modal (task D.5), over Operator → Moves: one move's steps one per line, the
//! current one with how long it has run, then its lease, fence, verification summary and error.
//! `Esc` closes it.

use termite::{Node, TextSpan};

use super::live::Live;
use super::parts::{Frame, date_time, progress, short_error, status, step_lines};
use crate::remote::operator::types::MoveDetail;
use crate::theme::Palette;
use crate::ui::{line, panel, span, strong};

/// Lines of the modal besides the steps.
const CHROME: u16 = 9;

pub fn view(live: &Live<MoveDetail>, base: u64, f: &Frame<'_>) -> Node {
    let mut rows = vec![status(base + 1, "Move", live, |d| d.generated_at, f)];
    match &live.data {
        Some(detail) => rows.extend(body(detail, base, f)),
        None => {
            if let Some(error) = &live.error {
                let text = format!("This move could not be shown: {}.", short_error(error));
                rows.push(line(base + 2, vec![span(text, f.p.danger)]));
            }
        }
    }
    rows.push(line(base + 90, vec![span("Esc closes", f.p.muted)]));
    panel(base, "Move", rows, f.p)
}

fn body(d: &MoveDetail, base: u64, f: &Frame<'_>) -> Vec<Node> {
    let p = f.p;
    let m = &d.tenant_move;
    let org = m.org_id.as_deref().unwrap_or("(no placement)");
    let mut rows = vec![
        line(
            base + 2,
            vec![
                strong(format!("{org}  "), p.accent),
                strong(format!("{} ──▶ {}  ", m.from, m.to), p.text),
                span(format!("{} · verify {}  ", m.mode, m.verify_mode), p.muted),
                progress(m, p),
            ],
        ),
        line(
            base + 3,
            vec![span(
                format!(
                    "move {} · started {} by {}",
                    m.id,
                    date_time(m.started_at),
                    d.started_by
                ),
                p.muted,
            )],
        ),
    ];
    rows.push(steps(d, base, f));
    rows.push(line(base + 5, facts(d, p)));
    rows.push(line(base + 6, verification(d, p)));
    if let Some(error) = &m.error {
        rows.push(line(
            base + 7,
            vec![span(format!("error: {error}"), p.danger)],
        ));
    }
    rows
}

/// The steps, in two columns when one does not fit.
fn steps(d: &MoveDetail, base: u64, f: &Frame<'_>) -> Node {
    let key = base + 100;
    let lines = step_lines(key + 10, &d.tenant_move, d.generated_at, f.p);
    let room = usize::from(f.height.saturating_sub(CHROME)).max(1);
    if lines.len() <= room {
        return Node::column(key, lines).class("move-steps");
    }
    let half = lines.len().div_ceil(2);
    let mut left = lines;
    let right = left.split_off(half);
    Node::row(
        key,
        vec![
            Node::column(key + 1, left).class("move-steps"),
            Node::column(key + 2, right).class("move-steps"),
        ],
    )
    .class("move-steps")
}

fn facts(d: &MoveDetail, p: &Palette) -> Vec<TextSpan> {
    let m = &d.tenant_move;
    let mut parts = vec![format!("fence attempts {}", m.fence_attempts)];
    if let Some(at) = d.fenced_at {
        parts.push(format!("fenced {}", date_time(at)));
    }
    parts.push(
        if d.lease_held {
            "lease held"
        } else {
            "no lease"
        }
        .to_owned(),
    );
    if d.force {
        parts.push("forced".to_owned());
    }
    if let Some(restarts) = d.sync_restarts {
        parts.push(format!("sync restarts {restarts}"));
    }
    if let Some(chunks) = d.pass1_chunks {
        parts.push(format!("pass 1: {} chunks", crate::ui::count(chunks)));
    }
    let mut spans = vec![span(parts.join(" · "), p.muted)];
    if m.abort_requested {
        spans.push(span(" · ", p.muted));
        spans.push(strong("abort requested", p.warning));
    }
    spans
}

fn verification(d: &MoveDetail, p: &Palette) -> Vec<TextSpan> {
    let Some(v) = d.verification else {
        return vec![span("verification: not run yet", p.muted)];
    };
    let (verdict, color) = if v.tables_differing == 0 {
        ("✓ every table matches".to_owned(), p.success)
    } else {
        (format!("✕ {} differing", v.tables_differing), p.danger)
    };
    vec![
        span(
            format!("verification: {} tables checked · ", v.tables_checked),
            p.muted,
        ),
        strong(verdict, color),
    ]
}
