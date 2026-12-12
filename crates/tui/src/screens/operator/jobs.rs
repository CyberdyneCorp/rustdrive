//! Operator → Jobs (task D.6): the job backlog per shard and kind, with a bar for the queue
//! and dead jobs in red. A shard the report could not reach gets a grey row with the reason,
//! and the totals say they leave it out (K18).

use std::time::Duration;

use termite::{Node, TextSpan};

use super::live::Clock;
use super::parts::{Frame, cell, excluding, header, right, row, status, window};
use super::{Cmd, Polled, Report, Request};
use crate::keys::Action as RootAction;
use crate::remote::operator::types::{JobBacklog, ShardJobs};
use crate::ui::{age, count, line, meter, span, strong};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub report: Report<JobBacklog>,
    pub cursor: usize,
}

impl Default for State {
    fn default() -> Self {
        Self {
            report: Report::every(Duration::from_secs(15), Request::Jobs),
            cursor: 0,
        }
    }
}

impl Polled for State {
    fn poll(&mut self, clock: &mut Clock, visible: bool) -> Option<Cmd> {
        self.report.poll(clock, visible)
    }

    fn retry(&mut self, clock: &mut Clock) -> Option<Cmd> {
        self.report.retry(clock)
    }
}

/// A list key: move the cursor over the rows.
pub fn act(state: &mut State, action: RootAction) {
    let rows = state.report.live.data.as_ref().map_or(0, |j| j.rows.len());
    let last = rows.saturating_sub(1);
    state.cursor = match action {
        RootAction::Down => (state.cursor + 1).min(last),
        RootAction::Up => state.cursor.saturating_sub(1),
        RootAction::Top => 0,
        RootAction::Bottom => last,
        _ => state.cursor,
    };
}

const COLUMNS: [(&str, usize); 6] = [
    ("SHARD", 6),
    ("KIND", 14),
    ("QUEUED", 22),
    ("RUNNING", 7),
    ("DEAD", 5),
    ("OLDEST DUE", 10),
];

/// Lines besides the rows.
const CHROME: u16 = 6;

pub fn view(state: &State, base: u64, f: &Frame<'_>) -> Node {
    let live = &state.report.live;
    let mut rows = vec![status(base + 1, "Job backlog", live, |j| j.generated_at, f)];
    let Some(jobs) = &live.data else {
        return Node::column(base, rows);
    };
    rows.push(totals(jobs, base + 2, f));
    rows.push(header(base + 3, &COLUMNS, f));
    let queued = jobs.rows.iter().map(|r| r.queued).max().unwrap_or(0);
    let fit = usize::from(f.height.saturating_sub(CHROME));
    for index in window(jobs.rows.len(), state.cursor, fit) {
        let cells = cells(&jobs.rows[index], queued, f);
        rows.push(row(
            base + 10 + index as u64,
            cells,
            index == state.cursor,
            f,
        ));
    }
    for (failed, key) in jobs.shards_failed.iter().zip(base + 5_000..) {
        let text = format!(
            "{}{}",
            cell(&failed.shard, 6),
            cell(
                &format!("no report: did not answer ({})", failed.reason),
                60
            )
        );
        rows.push(row(key, vec![span(text, f.p.border_strong)], false, f));
    }
    if jobs.rows.is_empty() && jobs.shards_failed.is_empty() {
        rows.push(line(
            base + 4,
            vec![span("No jobs on any shard.", f.p.muted)],
        ));
    }
    Node::column(base, rows)
}

fn totals(jobs: &JobBacklog, key: u64, f: &Frame<'_>) -> Node {
    let p = f.p;
    let sum = |field: fn(&ShardJobs) -> u64| jobs.rows.iter().map(field).sum::<u64>();
    let dead = sum(|r| r.dead);
    let mut spans = vec![
        span("Total ", p.muted),
        strong(count(sum(|r| r.queued)), p.text),
        span(" queued · ", p.muted),
        strong(count(sum(|r| r.running)), p.text),
        span(" running · ", p.muted),
        strong(count(dead), if dead > 0 { p.danger } else { p.text }),
        span(" dead", p.muted),
    ];
    let excluded = excluding(&jobs.shards_failed);
    if !excluded.is_empty() {
        spans.push(span(format!(" · {excluded}"), p.warning));
    }
    line(key, spans)
}

fn cells(r: &ShardJobs, most_queued: u64, f: &Frame<'_>) -> Vec<TextSpan> {
    let p = f.p;
    let (full, empty) = meter(r.queued, most_queued, 12);
    let dead_color = if r.dead > 0 { p.danger } else { p.muted };
    let oldest = r.oldest_due.map_or("-".to_owned(), |d| age(d.as_secs()));
    vec![
        strong(cell(&r.shard, 6) + " ", p.text),
        span(cell(&r.kind, 14) + " ", p.text),
        span(right(&count(r.queued), 7) + " ", p.text),
        span(full, p.accent),
        span(empty + "  ", p.border),
        span(right(&count(r.running), 7) + " ", p.info),
        strong(right(&count(r.dead), 5) + " ", dead_color),
        span(right(&oldest, 10), p.muted),
    ]
}
