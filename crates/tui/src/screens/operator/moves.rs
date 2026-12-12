//! Operator → Moves (task D.5): the tenant moves as a timeline, newest first. Each move shows
//! its mode's step sequence as the server sends it, the steps before the current one done and
//! the current one highlighted; its timings, fence attempts, a requested abort and its error.
//! `Enter` opens the move modal (`move_detail.rs`), `f` cycles all, unfinished and finished.

use std::time::Duration;

use termite::{Node, TextSpan};

use super::live::Clock;
use super::paged::{Meta, Page, Paged};
use super::parts::{
    Frame, between, date_time, named_track, named_width, progress, status, track, window,
};
use super::{Action, Cmd, PAGE_SIZE, Polled, Report, Request, Screen, load};
use crate::cmd::Cmd as RootCmd;
use crate::keys::{Action as RootAction, Binding, Key, Scope, bind_needing};
use crate::remote::operator::types::{Move, MoveDetail, MoveFilter, MovePage, MoveQuery};
use crate::remote::{Remote, RemoteError, RemoteResult};
use crate::screens::ScreenId;
use crate::ui::{line, span, strong};

const HERE: &[ScreenId] = &[Screen::Moves.id()];

pub const BINDINGS: &[Binding] = &[
    bind_needing(
        RootAction::Operator(Action::Detail),
        "Open the move's detail",
        &[&[Key::Enter], &[Key::Char('l')]],
        Scope::Screens(HERE),
        super::NEED,
    ),
    bind_needing(
        RootAction::Operator(Action::StateFilter),
        "Show all, unfinished or finished moves",
        &[&[Key::Char('f')]],
        Scope::Screens(HERE),
        super::NEED,
    ),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub list: Paged<Move>,
    pub filter: MoveFilter,
}

impl Default for State {
    fn default() -> Self {
        Self {
            list: Paged::every(Duration::from_secs(5)),
            filter: MoveFilter::default(),
        }
    }
}

impl State {
    fn query(&self, page_token: Option<String>) -> Request {
        Request::Moves(MoveQuery {
            filter: self.filter,
            page_size: PAGE_SIZE,
            page_token,
        })
    }

    fn load(&self, id: Option<u64>, token: Option<String>) -> Vec<RootCmd> {
        load(id.map(|id| Cmd::Load {
            id,
            request: self.query(token),
        }))
    }

    pub fn accept(
        &mut self,
        id: u64,
        now: Duration,
        result: RemoteResult<Page<Move>>,
    ) -> Option<RemoteError> {
        self.list.accept(id, now, result)
    }
}

impl Polled for State {
    fn poll(&mut self, clock: &mut Clock, visible: bool) -> Option<Cmd> {
        let id = self.list.poll(clock, visible)?;
        Some(Cmd::Load {
            id,
            request: self.query(None),
        })
    }

    fn retry(&mut self, clock: &mut Clock) -> Option<Cmd> {
        let id = self.list.retry(clock)?;
        Some(Cmd::Load {
            id,
            request: self.query(None),
        })
    }
}

/// A key on the timeline.
pub fn act(
    state: &mut State,
    detail: &mut Report<MoveDetail>,
    clock: &mut Clock,
    action: RootAction,
) -> Vec<RootCmd> {
    match action {
        RootAction::Operator(Action::Detail) => {
            let Some(m) = state.list.rows.get(state.list.cursor) else {
                return Vec::new();
            };
            detail.target(Request::Move(m.id));
            vec![RootCmd::Action(RootAction::Show(Screen::Move.id()))]
        }
        RootAction::Operator(Action::StateFilter) => {
            state.filter = state.filter.next();
            let id = state.list.restart(clock);
            state.load(Some(id), None)
        }
        list_key if state.list.step(list_key) => match state.list.more(clock) {
            Some((id, token)) => state.load(Some(id), Some(token)),
            None => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// One page of moves from the server, as the list keeps it.
pub async fn fetch(remote: &dyn Remote, query: &MoveQuery) -> RemoteResult<Page<Move>> {
    let MovePage {
        generated_at,
        moves,
        next_page_token,
    } = remote.moves(query).await?;
    let meta = Meta {
        generated_at,
        shards_failed: Vec::new(),
    };
    Ok((meta, moves, next_page_token))
}

// --- View -----------------------------------------------------------------------------------

/// Lines each move takes, with the blank one after it.
const BLOCK: u16 = 4;

pub fn view(state: &State, base: u64, f: &Frame<'_>) -> Node {
    let p = f.p;
    let list = &state.list;
    let mut rows = vec![status(base + 1, "Moves", &list.live, |m| m.generated_at, f)];
    rows.push(line(
        base + 2,
        vec![
            span("showing ", p.muted),
            strong(format!("{}  ", state.filter.as_str()), p.accent),
            span("f filter · Enter details", p.muted),
        ],
    ));
    let generated_at = list.live.data.as_ref().map(|m| m.generated_at);
    let fit = usize::from(f.height.saturating_sub(3) / BLOCK).max(1);
    for index in window(list.rows.len(), list.cursor, fit) {
        let key = base + 10 + index as u64 * 10;
        let selected = index == list.cursor;
        rows.extend(block(&list.rows[index], key, selected, generated_at, f));
    }
    if list.rows.is_empty() && list.live.data.is_some() {
        rows.push(line(base + 3, vec![span("No moves.", p.muted)]));
    }
    if list.has_more() {
        let text = "more below: move past the last move to load them";
        rows.push(line(base + 4, vec![span(text, p.muted)]));
    }
    Node::column(base, rows)
}

/// One move: who and where, its track, and what went wrong.
fn block(
    m: &Move,
    key: u64,
    selected: bool,
    generated_at: Option<time::OffsetDateTime>,
    f: &Frame<'_>,
) -> Vec<Node> {
    let p = f.p;
    let marker = if selected {
        strong("▌", p.accent)
    } else {
        span(" ", p.muted)
    };
    let org = m.org_id.as_deref().unwrap_or("(no placement)");
    let mut head = vec![
        marker.clone(),
        strong(
            format!("{org:<9} "),
            if selected { p.accent } else { p.text },
        ),
        strong(format!("{} → {}  ", m.from, m.to), p.text),
        span(format!("{} · verify {}  ", m.mode, m.verify_mode), p.muted),
        progress(m, p),
    ];
    head.extend(timing(m, generated_at, f));
    let mut steps = vec![marker.clone(), span(" ", p.muted)];
    let named = f.wide() && named_width(m) + 2 <= usize::from(f.width);
    steps.extend(if named {
        named_track(m, p)
    } else {
        track(m, p)
    });
    let mut lines = vec![
        line(key, head),
        line(key + 1, steps),
        line(key + 2, notes(m, marker, f)),
    ];
    if selected {
        lines = lines.into_iter().map(|l| l.class("selected")).collect();
    }
    lines.push(line(key + 3, Vec::new()));
    lines
}

/// When it started, and how long its step has run (as of the answer), or when it finished.
fn timing(m: &Move, generated_at: Option<time::OffsetDateTime>, f: &Frame<'_>) -> Vec<TextSpan> {
    let p = f.p;
    let mut spans = vec![span(
        format!("  started {}", date_time(m.started_at)),
        p.muted,
    )];
    match (m.finished_at, generated_at) {
        (Some(done), _) => spans.push(span(
            format!(" · took {}", between(m.started_at, done)),
            p.muted,
        )),
        (None, Some(now)) => spans.push(span(
            format!(" · in step {}", between(m.step_started_at, now)),
            p.muted,
        )),
        (None, None) => {}
    }
    spans
}

/// Fence attempts, a requested abort and the error.
fn notes(m: &Move, marker: TextSpan, f: &Frame<'_>) -> Vec<TextSpan> {
    let p = f.p;
    let mut spans = vec![
        marker,
        span(format!(" fence attempts {}", m.fence_attempts), p.muted),
    ];
    if m.abort_requested {
        spans.push(span(" · ", p.muted));
        spans.push(strong("abort requested", p.warning));
    }
    if let Some(error) = &m.error {
        spans.push(span(" · ", p.muted));
        spans.push(span(format!("error: {error}"), p.danger));
    }
    spans
}
