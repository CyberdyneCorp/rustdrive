//! Update tests of the operator screens on plain state and messages: polling while visible,
//! single-flight, backoff and `Retry-After`, a denial that stops polling, stale answers, the
//! filters, paging and the detail modals, and the 404 that says the operator API is off.

use std::time::Duration;

use super::*;
use crate::remote::operator::demo;
use crate::remote::operator::types::{MoveFilter, ShardFailed};

const S: Duration = Duration::from_secs(1);

/// The request of the one command in `cmds`.
fn request(cmds: &[RootCmd]) -> (u64, Request) {
    match cmds {
        [RootCmd::Operator(Cmd::Load { id, request })] => (*id, request.clone()),
        other => panic!("expected one operator request: {other:?}"),
    }
}

fn overview() -> Overview {
    demo::demo_overview()
}

#[test]
fn every_tab_needs_the_install_permission_and_the_admin_scope() {
    for tab in TABS {
        assert_eq!(tab.need, Some(NEED), "{}", tab.title);
    }
    assert_eq!(Screen::ALL.len(), TABS.len() + 2, "and the two modals");
    for screen in Screen::ALL {
        assert_eq!(
            screen.is_modal(),
            matches!(screen, Screen::Tenant | Screen::Move)
        );
        assert!(!screen.takes_text() && !screen.is_form());
    }
}

#[test]
fn a_visible_screen_polls_on_its_interval_and_a_hidden_one_never() {
    let mut state = State::default();
    assert_eq!(tick(&mut state, None, Duration::ZERO), []);
    let (id, sent) = request(&tick(&mut state, Some(Screen::Shards), Duration::ZERO));
    assert_eq!(sent, Request::Shards);
    let again = tick(&mut state, Some(Screen::Shards), S);
    assert_eq!(again, [], "single-flight");
    let list = ShardList {
        generated_at: demo::generated_at(),
        shards: Vec::new(),
    };
    update(&mut state, Msg::Shards(id, Ok(list)));
    assert_eq!(tick(&mut state, Some(Screen::Shards), 5 * S), []);
    assert_eq!(
        request(&tick(&mut state, Some(Screen::Shards), 6 * S)).1,
        Request::Shards
    );
    // Overview's schedule is its own, and nothing runs for it while Shards is shown.
    assert!(state.overview.live.data.is_none());
    assert_eq!(tick(&mut state, None, 60 * S), []);
}

#[test]
fn shown_loads_at_once_and_the_next_tick_does_not_load_again() {
    let mut state = State::default();
    let (_, sent) = request(&shown(&mut state, Screen::Overview));
    assert_eq!(sent, Request::Overview);
    assert_eq!(tick(&mut state, Some(Screen::Overview), Duration::ZERO), []);
}

#[test]
fn a_failed_refresh_keeps_the_last_answer_and_waits_for_retry_after() {
    let mut state = State::default();
    let (id, _) = request(&shown(&mut state, Screen::Overview));
    update(&mut state, Msg::Overview(id, Box::new(Ok(overview()))));
    let (id, _) = request(&tick(&mut state, Some(Screen::Overview), 5 * S));
    let limited = RemoteError::RateLimited {
        retry_after: Some(30 * S),
    };
    let cmds = update(
        &mut state,
        Msg::Overview(id, Box::new(Err(limited.clone()))),
    );
    assert_eq!(cmds, [], "a 429 is shown on the screen, nothing else");
    assert!(state.overview.live.stale());
    assert_eq!(state.overview.live.error, Some(limited));
    assert_eq!(tick(&mut state, Some(Screen::Overview), 34 * S), []);
    assert_ne!(tick(&mut state, Some(Screen::Overview), 35 * S), []);
}

#[test]
fn a_503_backs_off_and_is_never_a_denial() {
    let mut state = State::default();
    let (id, _) = request(&shown(&mut state, Screen::Usage));
    let unavailable = RemoteError::Unavailable { retry_after: None };
    let cmds = update(&mut state, Msg::Usage(id, Err(unavailable)));
    assert_eq!(cmds, []);
    assert!(!state.take_switched_off());
    assert!(!state.usage.live.poller.stopped());
}

#[test]
fn a_denial_stops_polling_rereads_the_grants_and_ctrl_r_retries() {
    let mut state = State::default();
    let (id, _) = request(&shown(&mut state, Screen::Jobs));
    let denied = RemoteError::Forbidden {
        message: "no".into(),
    };
    let cmds = update(&mut state, Msg::Jobs(id, Err(denied)));
    assert_eq!(cmds, [RootCmd::Login(login::Cmd::Identify)]);
    assert_eq!(tick(&mut state, Some(Screen::Jobs), 600 * S), []);
    let retry = Delivery::Action(RootAction::RefreshNow);
    assert_eq!(
        request(&deliver(&mut state, Screen::Jobs, retry)).1,
        Request::Jobs
    );
}

#[test]
fn an_ended_session_goes_back_to_sign_in() {
    let mut state = State::default();
    let (id, _) = request(&shown(&mut state, Screen::Shards));
    let cmds = update(
        &mut state,
        Msg::Shards(id, Err(RemoteError::Unauthenticated)),
    );
    assert_eq!(
        cmds,
        [RootCmd::Fail {
            screen: Screen::Shards.id(),
            error: RemoteError::Unauthenticated
        }]
    );
}

#[test]
fn a_404_from_a_list_means_the_api_is_off_but_not_from_a_detail() {
    let mut state = State::default();
    let (id, _) = request(&shown(&mut state, Screen::Moves));
    update(&mut state, Msg::Moves(id, Err(RemoteError::NotFound)));
    assert!(state.take_switched_off());
    assert!(!state.take_switched_off(), "said once");
    state.tenant.target(Request::Tenant("org-gone".into()));
    let (id, _) = request(&shown(&mut state, Screen::Tenant));
    update(
        &mut state,
        Msg::Tenant(id, Box::new(Err(RemoteError::NotFound))),
    );
    assert!(!state.take_switched_off());
    assert_eq!(state.tenant.live.error, Some(RemoteError::NotFound));
    // A later GET /v1/me lists the permission again: it stays taken until the session ends.
    let mut caps = Capabilities::default();
    caps.install.insert(PERMISSION.into());
    state.restrict(&mut caps);
    assert!(caps.install.is_empty());
    assert_eq!(
        state.closed_reason(),
        Some("the server's operator API is off")
    );
    state.forget();
    caps.install.insert(PERMISSION.into());
    state.restrict(&mut caps);
    assert!(caps.install.contains(PERMISSION));
    assert_eq!(state.closed_reason(), None);
}

#[test]
fn replies_of_an_ended_session_are_dropped() {
    let mut state = State::default();
    let (id, _) = request(&shown(&mut state, Screen::Overview));
    state.forget();
    update(&mut state, Msg::Overview(id, Box::new(Ok(overview()))));
    assert_eq!(state.overview.live.data, None);
    let (next, _) = request(&shown(&mut state, Screen::Overview));
    assert!(next > id, "the counter keeps moving");
}

fn tenant_page(rows: &[(&str, &str)], next: Option<&str>) -> paged::Page<Tenant> {
    let tenants = rows
        .iter()
        .map(|(org, shard)| Tenant {
            tenant_id: Uuid::nil(),
            org_id: (*org).into(),
            shard: (*shard).into(),
            epoch: 1,
            state: "active".into(),
            bytes: (*shard != "s3").then_some(org.len() as u64),
            blobs: None,
            quota_bytes: None,
            routing_keys: crate::remote::operator::types::RoutingKeys::default(),
        })
        .collect();
    let meta = paged::Meta {
        generated_at: demo::generated_at(),
        shards_failed: vec![ShardFailed {
            shard: "s3".into(),
            reason: "timeout".into(),
        }],
    };
    (meta, tenants, next.map(Into::into))
}

fn key(state: &mut State, screen: Screen, action: RootAction) -> Vec<RootCmd> {
    deliver(state, screen, Delivery::Action(action))
}

fn op(action: Action) -> RootAction {
    RootAction::Operator(action)
}

#[test]
fn tenant_filters_go_to_the_server_and_round_trip_back_to_all() {
    let mut state = State::default();
    let (id, _) = request(&shown(&mut state, Screen::Tenants));
    let page = tenant_page(&[("a", "s1"), ("bb", "s2")], None);
    update(&mut state, Msg::Tenants(id, Ok(page)));
    let shards = ["s1", "s2", "s3"];
    for shard in shards {
        let (id, sent) = request(&key(&mut state, Screen::Tenants, op(Action::ShardFilter)));
        let Request::Tenants(query) = sent else {
            panic!("{sent:?}")
        };
        assert_eq!(
            query.shard.as_deref(),
            Some(shard),
            "s3 is known from shardsFailed"
        );
        assert_eq!(query.page_token, None);
        update(&mut state, Msg::Tenants(id, Ok(tenant_page(&[], None))));
    }
    let (id, sent) = request(&key(&mut state, Screen::Tenants, op(Action::ShardFilter)));
    assert!(matches!(
        sent,
        Request::Tenants(TenantQuery { shard: None, .. })
    ));
    update(&mut state, Msg::Tenants(id, Ok(tenant_page(&[], None))));
    let (_, sent) = request(&key(&mut state, Screen::Tenants, op(Action::StateFilter)));
    let Request::Tenants(query) = sent else {
        panic!("{sent:?}")
    };
    assert_eq!(query.state.as_deref(), Some("provisioning"));
}

#[test]
fn tenants_page_at_the_end_and_sort_by_size_with_unknown_sizes_last() {
    let mut state = State::default();
    let (id, _) = request(&shown(&mut state, Screen::Tenants));
    let first = tenant_page(&[("a", "s1"), ("ccc", "s3")], Some("o2"));
    update(&mut state, Msg::Tenants(id, Ok(first)));
    assert_eq!(key(&mut state, Screen::Tenants, RootAction::Down), []);
    let (id, sent) = request(&key(&mut state, Screen::Tenants, RootAction::Down));
    let Request::Tenants(query) = sent else {
        panic!("{sent:?}")
    };
    assert_eq!(query.page_token.as_deref(), Some("o2"));
    let second = tenant_page(&[("bb", "s2")], None);
    update(&mut state, Msg::Tenants(id, Ok(second)));
    assert_eq!(state.tenants.list.rows.len(), 3);
    key(&mut state, Screen::Tenants, op(Action::Sort));
    let order: Vec<&str> = state
        .tenants
        .ordered()
        .iter()
        .map(|t| t.org_id.as_str())
        .collect();
    assert_eq!(
        order,
        ["bb", "a", "ccc"],
        "largest first, the unknown size last"
    );
}

#[test]
fn enter_opens_the_selected_rows_modal_and_loads_it() {
    let mut state = State::default();
    let (id, _) = request(&shown(&mut state, Screen::Tenants));
    update(
        &mut state,
        Msg::Tenants(id, Ok(tenant_page(&[("a", "s1"), ("bb", "s2")], None))),
    );
    key(&mut state, Screen::Tenants, RootAction::Down);
    let cmds = key(&mut state, Screen::Tenants, op(Action::Detail));
    assert_eq!(
        cmds,
        [RootCmd::Action(RootAction::Show(Screen::Tenant.id()))]
    );
    let (id, sent) = request(&shown(&mut state, Screen::Tenant));
    assert_eq!(sent, Request::Tenant("bb".into()));
    let unavailable = RemoteError::Unavailable { retry_after: None };
    update(&mut state, Msg::Tenant(id, Box::new(Err(unavailable))));
    // The root reports nothing visible while the modal is open: no refresh on its own.
    assert_eq!(tick(&mut state, None, 600 * S), []);
    let retry = Delivery::Action(RootAction::RefreshNow);
    let (_, sent) = request(&deliver(&mut state, Screen::Tenant, retry));
    assert_eq!(sent, Request::Tenant("bb".into()), "Ctrl+r reloads it");
}

#[test]
fn the_moves_filter_cycles_and_reloads() {
    let mut state = State::default();
    let filters: Vec<MoveFilter> = (0..3)
        .map(|_| {
            let (id, sent) = request(&key(&mut state, Screen::Moves, op(Action::StateFilter)));
            let Request::Moves(query) = sent else {
                panic!("{sent:?}")
            };
            update(&mut state, Msg::Moves(id, Ok(move_page())));
            query.filter
        })
        .collect();
    assert_eq!(
        filters,
        [
            MoveFilter::Unfinished,
            MoveFilter::Finished,
            MoveFilter::All
        ]
    );
}

fn move_page() -> paged::Page<Move> {
    let meta = paged::Meta {
        generated_at: demo::generated_at(),
        shards_failed: Vec::new(),
    };
    (meta, Vec::new(), None)
}

#[test]
fn a_retry_after_holds_the_filter_and_page_keys_of_a_list() {
    let mut state = State::default();
    let (id, _) = request(&shown(&mut state, Screen::Tenants));
    let first = tenant_page(&[("a", "s1")], Some("o1"));
    update(&mut state, Msg::Tenants(id, Ok(first)));
    let (id, _) = request(&key(&mut state, Screen::Tenants, RootAction::Down));
    let limited = RemoteError::RateLimited {
        retry_after: Some(30 * S),
    };
    update(&mut state, Msg::Tenants(id, Err(limited)));
    for second in [1, 10, 29] {
        assert_eq!(tick(&mut state, Some(Screen::Tenants), second * S), []);
        for action in [
            RootAction::Down,
            op(Action::ShardFilter),
            op(Action::StateFilter),
        ] {
            let cmds = key(&mut state, Screen::Tenants, action);
            assert_eq!(cmds, [], "{action:?} at {second} s");
        }
    }
    // The backoff (twice the 60 s interval) outlasts the Retry-After.
    assert_eq!(tick(&mut state, Some(Screen::Tenants), 119 * S), []);
    let (_, sent) = request(&tick(&mut state, Some(Screen::Tenants), 120 * S));
    let Request::Tenants(query) = sent else {
        panic!("{sent:?}")
    };
    assert_eq!(query.page_token, None, "the latest filters' first page");
    assert!(query.state.is_some(), "{query:?}");
}

#[test]
fn a_filter_during_a_scheduled_refresh_waits_for_it() {
    let mut state = State::default();
    let (id, _) = request(&shown(&mut state, Screen::Moves));
    update(&mut state, Msg::Moves(id, Ok(move_page())));
    let (refresh, _) = request(&tick(&mut state, Some(Screen::Moves), 5 * S));
    let filter = key(&mut state, Screen::Moves, op(Action::StateFilter));
    assert_eq!(filter, [], "one request per screen in flight");
    assert_eq!(tick(&mut state, Some(Screen::Moves), 6 * S), []);
    update(&mut state, Msg::Moves(refresh, Ok(move_page())));
    let (_, sent) = request(&tick(&mut state, Some(Screen::Moves), 6 * S));
    let Request::Moves(query) = sent else {
        panic!("{sent:?}")
    };
    assert_eq!(query.filter, MoveFilter::Unfinished);
}
