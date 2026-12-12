//! Operator → Tenants (task D.4): every tenant's placement and size, a page at a time, with
//! shard and state filters (sent to the server) and an order by size (over the rows loaded).
//! `Enter` opens the tenant modal (`tenant.rs`). A tenant whose shard did not answer shows its
//! size as unavailable, never as zero.

use std::collections::BTreeSet;

use termite::{Node, TextSpan};

use super::live::Clock;
use super::paged::{Meta, Page, Paged};
use super::parts::{Frame, cell, failed_line, gauge, header, right, row, size, status, window};
use super::{Action, Cmd, PAGE_SIZE, Polled, Report, Request, Screen, load};
use crate::cmd::Cmd as RootCmd;
use crate::keys::{Action as RootAction, Binding, Key, Scope, bind_needing};
use crate::remote::operator::types::{
    TENANT_STATES, Tenant, TenantDetail, TenantPage, TenantQuery,
};
use crate::remote::{Remote, RemoteResult};
use crate::screens::ScreenId;
use crate::ui::{line, span, strong};

const HERE: &[ScreenId] = &[Screen::Tenants.id()];

pub const BINDINGS: &[Binding] = &[
    bind_needing(
        RootAction::Operator(Action::Detail),
        "Open the tenant's detail",
        &[&[Key::Enter], &[Key::Char('l')]],
        Scope::Screens(HERE),
        super::NEED,
    ),
    bind_needing(
        RootAction::Operator(Action::ShardFilter),
        "Filter tenants by shard",
        &[&[Key::Char('f')]],
        Scope::Screens(HERE),
        super::NEED,
    ),
    bind_needing(
        RootAction::Operator(Action::StateFilter),
        "Filter tenants by state",
        &[&[Key::Char('t')]],
        Scope::Screens(HERE),
        super::NEED,
    ),
    bind_needing(
        RootAction::Operator(Action::Sort),
        "Order the loaded tenants by size",
        &[&[Key::Char('s')]],
        Scope::Screens(HERE),
        super::NEED,
    ),
];

/// The order of the rows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Order {
    /// As the server lists them.
    #[default]
    Listed,
    Largest,
    Smallest,
}

impl Order {
    fn next(self) -> Self {
        match self {
            Self::Listed => Self::Largest,
            Self::Largest => Self::Smallest,
            Self::Smallest => Self::Listed,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Listed => "listed",
            Self::Largest => "size ↓",
            Self::Smallest => "size ↑",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub list: Paged<Tenant>,
    pub shard: Option<String>,
    #[expect(clippy::struct_field_names, reason = "the API's `state` filter")]
    pub state: Option<String>,
    pub order: Order,
    /// Every shard seen in an answer, for the shard filter.
    pub known_shards: BTreeSet<String>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            list: Paged::every(std::time::Duration::from_secs(60)),
            shard: None,
            state: None,
            order: Order::default(),
            known_shards: BTreeSet::new(),
        }
    }
}

impl State {
    fn query(&self, page_token: Option<String>) -> Request {
        Request::Tenants(TenantQuery {
            shard: self.shard.clone(),
            state: self.state.clone(),
            page_size: PAGE_SIZE,
            page_token,
        })
    }

    /// The rows in the chosen order. Tenants without a size (their shard did not answer)
    /// come last either way.
    pub fn ordered(&self) -> Vec<&Tenant> {
        let mut rows: Vec<&Tenant> = self.list.rows.iter().collect();
        match self.order {
            Order::Listed => {}
            Order::Largest => rows.sort_by_key(|t| (t.bytes.is_none(), std::cmp::Reverse(t.bytes))),
            Order::Smallest => rows.sort_by_key(|t| (t.bytes.is_none(), t.bytes)),
        }
        rows
    }

    pub fn accept(
        &mut self,
        id: u64,
        now: std::time::Duration,
        result: RemoteResult<Page<Tenant>>,
    ) -> Option<crate::remote::RemoteError> {
        if let Ok((meta, rows, _)) = &result {
            let shards = rows.iter().map(|t| &t.shard);
            let failed = meta.shards_failed.iter().map(|f| &f.shard);
            self.known_shards.extend(shards.chain(failed).cloned());
        }
        self.list.accept(id, now, result)
    }

    /// The next filter value after `current` in `values`, then none, wrapping around.
    fn cycle(current: Option<&String>, values: Vec<String>) -> Option<String> {
        match current {
            None => values.into_iter().next(),
            Some(current) => {
                let mut after = values.into_iter().skip_while(|v| v != current);
                after.nth(1)
            }
        }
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

/// A key on the tenants table.
pub fn act(
    state: &mut State,
    detail: &mut Report<TenantDetail>,
    clock: &mut Clock,
    action: RootAction,
) -> Vec<RootCmd> {
    match action {
        RootAction::Operator(Action::Detail) => open(state, detail),
        RootAction::Operator(Action::ShardFilter) => {
            let shards = state.known_shards.iter().cloned().collect();
            state.shard = State::cycle(state.shard.as_ref(), shards);
            reload(state, clock)
        }
        RootAction::Operator(Action::StateFilter) => {
            let states = TENANT_STATES.map(String::from).to_vec();
            state.state = State::cycle(state.state.as_ref(), states);
            reload(state, clock)
        }
        RootAction::Operator(Action::Sort) => {
            state.order = state.order.next();
            state.list.cursor = 0;
            Vec::new()
        }
        list_key if state.list.step(list_key) => {
            let more = state.list.more(clock);
            load(more.map(|(id, token)| Cmd::Load {
                id,
                request: state.query(Some(token)),
            }))
        }
        _ => Vec::new(),
    }
}

/// A filter changed: the first page of the new query, at once unless the schedule holds it
/// (a request in flight, a backoff, a 403 stop); the next due poll then sends it.
fn reload(state: &mut State, clock: &mut Clock) -> Vec<RootCmd> {
    let id = state.list.restart(clock);
    load(id.map(|id| Cmd::Load {
        id,
        request: state.query(None),
    }))
}

/// `Enter`: the selected tenant's modal.
fn open(state: &State, detail: &mut Report<TenantDetail>) -> Vec<RootCmd> {
    let Some(tenant) = state.ordered().get(state.list.cursor).copied() else {
        return Vec::new();
    };
    detail.target(Request::Tenant(tenant.org_id.clone()));
    vec![RootCmd::Action(RootAction::Show(Screen::Tenant.id()))]
}

/// One page of tenants from the server, as the list keeps it.
pub async fn fetch(remote: &dyn Remote, query: &TenantQuery) -> RemoteResult<Page<Tenant>> {
    let TenantPage {
        generated_at,
        tenants,
        next_page_token,
        shards_failed,
    } = remote.tenants(query).await?;
    let meta = Meta {
        generated_at,
        shards_failed,
    };
    Ok((meta, tenants, next_page_token))
}

// --- View -----------------------------------------------------------------------------------

/// Lines above and below the table.
const CHROME: u16 = 5;

/// What an empty, unfiltered tenant list means: no organization is placed on a shard.
pub const NO_TENANTS: &str =
    "No tenants placed: this node runs unsharded (database.shards.* is not set).";

pub fn view(state: &State, base: u64, f: &Frame<'_>) -> Node {
    let p = f.p;
    let list = &state.list;
    let mut rows = vec![status(
        base + 1,
        "Tenants",
        &list.live,
        |m| m.generated_at,
        f,
    )];
    rows.push(filters(state, base + 2, f));
    let failed = list.live.data.as_ref().map(|m| m.shards_failed.as_slice());
    rows.extend(failed.and_then(|failed| failed_line(base + 3, failed, f)));
    let columns = columns(f);
    rows.push(header(base + 4, &columns, f));
    let ordered = state.ordered();
    let fit = usize::from(f.height.saturating_sub(CHROME));
    for index in window(ordered.len(), list.cursor, fit) {
        let cells = cells(ordered[index], &columns, f);
        let selected = index == list.cursor;
        rows.push(row(base + 10 + index as u64, cells, selected, f));
    }
    if ordered.is_empty() && list.live.data.is_some() {
        let unfiltered = state.shard.is_none() && state.state.is_none() && !list.has_more();
        let text = if unfiltered {
            NO_TENANTS
        } else {
            "No tenant matches."
        };
        rows.push(line(base + 5, vec![span(text, p.muted)]));
    }
    rows.push(footer(state, base + 6, f));
    Node::column(base, rows)
}

fn filters(state: &State, key: u64, f: &Frame<'_>) -> Node {
    let p = f.p;
    let chip = |name: &str, value: &str| {
        vec![
            span(format!("{name} "), p.muted),
            strong(format!("{value}  "), p.accent),
        ]
    };
    let mut spans = chip("shard", state.shard.as_deref().unwrap_or("all"));
    spans.extend(chip("state", state.state.as_deref().unwrap_or("all")));
    spans.extend(chip("order", state.order.label()));
    spans.push(span(
        "f shard · t state · s order loaded · Enter details",
        p.muted,
    ));
    line(key, spans)
}

fn footer(state: &State, key: u64, f: &Frame<'_>) -> Node {
    let p = f.p;
    let list = &state.list;
    let mut text = format!("{} tenants loaded", list.rows.len());
    if list.has_more() {
        text.push_str(" · more below: move past the last row to load them");
    }
    if list.dropped {
        text.push_str(" · the first rows were dropped (2,000 at most)");
    }
    line(key, vec![span(text, p.muted)])
}

/// The columns that fit: identity, placement and size always; blobs and routing keys on wide
/// pages.
fn columns(f: &Frame<'_>) -> Vec<(&'static str, usize)> {
    let mut columns = vec![
        ("ORG", 9),
        ("SHARD", 5),
        ("STATE", 12),
        ("EPOCH", 5),
        ("SIZE", 11),
        ("QUOTA", 14),
    ];
    if f.wide() {
        columns.extend([("BLOBS", 9), ("LINKS REQS KEYS SITES", 22), ("TENANT", 36)]);
    }
    columns
}

fn cells(tenant: &Tenant, columns: &[(&str, usize)], f: &Frame<'_>) -> Vec<TextSpan> {
    let p = f.p;
    let state_color = match tenant.state.as_str() {
        "moving" => p.info,
        "provisioning" => p.warning,
        _ => p.text,
    };
    let mut spans = vec![
        strong(cell(&tenant.org_id, 9) + " ", p.text),
        span(cell(&tenant.shard, 5) + " ", p.muted),
        span(cell(&tenant.state, 12) + " ", state_color),
        span(right(&tenant.epoch.to_string(), 5) + " ", p.muted),
    ];
    spans.extend(sizes(tenant, f));
    if columns.len() > 6 {
        let keys = tenant.routing_keys;
        let blobs = tenant.blobs.map_or("-".into(), crate::ui::count);
        spans.push(span(right(&blobs, 9) + " ", p.muted));
        spans.push(span(
            format!(
                "{:>5} {:>4} {:>4} {:>5}  ",
                keys.share_link, keys.file_request, keys.access_key, keys.site_slug
            ),
            p.muted,
        ));
        spans.push(span(tenant.tenant_id.to_string(), p.muted));
    }
    spans
}

/// The size and quota cells: "unavailable" when the shard did not answer.
fn sizes(tenant: &Tenant, f: &Frame<'_>) -> Vec<TextSpan> {
    let p = f.p;
    let Some(bytes) = tenant.bytes else {
        return vec![
            span(cell("unavailable", 11) + " ", p.muted),
            span(cell("—", 14), p.muted),
        ];
    };
    let mut spans = vec![span(right(&size(bytes), 11) + " ", p.text)];
    match tenant.quota_bytes {
        Some(quota) => spans.extend(gauge(bytes, quota, 8, f)),
        None => spans.push(span(cell("no quota", 13), p.muted)),
    }
    spans.push(span(" ", p.muted));
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_cycle_through_the_values_then_none() {
        let values = || vec!["s1".to_owned(), "s2".to_owned()];
        assert_eq!(State::cycle(None, values()).as_deref(), Some("s1"));
        let s1 = "s1".to_owned();
        assert_eq!(State::cycle(Some(&s1), values()).as_deref(), Some("s2"));
        let s2 = "s2".to_owned();
        assert_eq!(State::cycle(Some(&s2), values()), None);
    }
}
