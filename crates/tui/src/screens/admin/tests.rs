//! Unit tests of the Admin section's routing: polling only the visible screen, dialogs that
//! resume a screen's polling unless a 403 stopped it, the typed-confirmation timer, and late
//! replies after the root closed the dialog.

use super::kit::dialog::{Dialog, IDLE_TICKS, Intent, Line};
use super::*;
use crate::remote::RemoteError;
use crate::remote::admin::types::{Job, JobState, Page};

fn action(action: Action) -> Delivery {
    Delivery::Action(RootAction::Admin(action))
}

fn wait_of(cmds: &[RootCmd]) -> Option<(Screen, u64)> {
    cmds.iter().find_map(|cmd| match cmd {
        RootCmd::Admin(Cmd::Wait {
            screen, generation, ..
        }) => Some((*screen, *generation)),
        _ => None,
    })
}

fn loads(cmds: &[RootCmd]) -> usize {
    let load = |c: &&RootCmd| matches!(c, RootCmd::Admin(Cmd::Jobs(jobs::Cmd::Load { .. })));
    cmds.iter().filter(load).count()
}

/// Jobs shown and answered once: the next refresh is scheduled.
fn jobs_polling() -> (State, u64) {
    let mut state = State::default();
    let cmds = shown(&mut state, Screen::Jobs);
    assert_eq!(loads(&cmds), 1);
    let request = state.jobs.load.request;
    let page = Page::<Job> {
        rows: Vec::new(),
        next: None,
    };
    let reply = Msg::Jobs(jobs::Msg::Loaded {
        request,
        more: false,
        result: Ok(page),
    });
    let cmds = update(&mut state, reply);
    let (screen, generation) = wait_of(&cmds).expect("the next refresh");
    assert_eq!(screen, Screen::Jobs);
    (state, generation)
}

#[test]
fn a_timer_of_another_screen_or_chain_loads_nothing() {
    let (mut state, generation) = jobs_polling();
    // Delivered to Keys (the visible screen): Jobs is hidden, so its chain ends.
    let cmds = deliver(
        &mut state,
        Screen::Keys,
        action(Action::Poll(Screen::Jobs, generation)),
    );
    assert_eq!(loads(&cmds), 0);
    // An old chain on the visible screen.
    let cmds = deliver(
        &mut state,
        Screen::Jobs,
        action(Action::Poll(Screen::Jobs, generation - 1)),
    );
    assert_eq!(loads(&cmds), 0);
    // The current one.
    let cmds = deliver(
        &mut state,
        Screen::Jobs,
        action(Action::Poll(Screen::Jobs, generation)),
    );
    assert_eq!(loads(&cmds), 1);
}

#[test]
fn closing_a_dialog_resumes_polling_unless_a_403_stopped_it() {
    let (mut state, _) = jobs_polling();
    let job = uuid::Uuid::from_u128(1);
    let dialog = Dialog::confirm(Screen::Jobs, "Requeue", Intent::Requeue(job), Vec::new());
    state.shared.open(dialog.clone());
    let cmds = deliver(&mut state, Screen::Confirm, action(Action::Close));
    assert!(cmds.contains(&RootCmd::Action(RootAction::Back)));
    assert_eq!(loads(&cmds), 1, "the screen is visible again");

    state.shared.open(dialog);
    let refused = Msg::Jobs(jobs::Msg::Requeued {
        job,
        result: Err(RemoteError::Forbidden {
            message: "no".into(),
        }),
    });
    let cmds = update(&mut state, refused);
    assert!(cmds.contains(&RootCmd::Login(crate::screens::login::Cmd::Identify)));
    assert!(state.jobs.poll.stopped);
    let cmds = deliver(&mut state, Screen::Confirm, action(Action::Close));
    assert_eq!(
        loads(&cmds),
        0,
        "a 403 stops polling until the user retries"
    );
}

#[test]
fn a_reply_after_the_root_closed_the_dialog_navigates_nowhere() {
    let (mut state, _) = jobs_polling();
    let job = uuid::Uuid::from_u128(1);
    let dialog = Dialog::confirm(Screen::Jobs, "Requeue", Intent::Requeue(job), Vec::new());
    state.shared.open(dialog);
    closed(&mut state);
    let requeued = Job {
        id: job,
        kind: "thumbnail".into(),
        state: JobState::Queued,
        attempts: 0,
        max_attempts: 5,
        run_at: time::OffsetDateTime::UNIX_EPOCH,
        updated_at: time::OffsetDateTime::UNIX_EPOCH,
        last_error: None,
    };
    let cmds = update(
        &mut state,
        Msg::Jobs(jobs::Msg::Requeued {
            job,
            result: Ok(requeued),
        }),
    );
    assert!(
        !cmds.contains(&RootCmd::Action(RootAction::Back)),
        "{cmds:?}"
    );
}

#[test]
fn the_typed_timer_ticks_until_a_minute_without_input() {
    let mut state = State::default();
    let dialog = Dialog::typed(
        Screen::Keys,
        "Shred",
        Intent::ShredTenant(uuid::Uuid::nil()),
        "Tenant ID",
        "x".into(),
    )
    .with_body(vec![Line::plain("Type it")]);
    let cmds = state.shared.open_typed(dialog);
    let generation = state.shared.timers;
    assert!(cmds.contains(&RootCmd::Admin(Cmd::Expire { generation })));
    for _ in 1..IDLE_TICKS {
        let cmds = deliver(&mut state, Screen::Form, action(Action::Expire(generation)));
        assert_eq!(
            cmds,
            [RootCmd::Admin(Cmd::Expire { generation })],
            "one timer re-armed"
        );
    }
    // Another chain's tick does nothing and ends that chain.
    let cmds = deliver(
        &mut state,
        Screen::Form,
        action(Action::Expire(generation + 1)),
    );
    assert_eq!(cmds.len(), 0);
    let cmds = deliver(&mut state, Screen::Form, action(Action::Expire(generation)));
    assert!(cmds.contains(&RootCmd::Action(RootAction::Back)));
    assert!(state.shared.dialog.is_none());
    let flash = state.shared.flash_of(Screen::Keys).unwrap();
    assert_eq!(
        flash.text,
        "Cancelled after 60 s without input; nothing was sent."
    );
}

fn waits(cmds: &[RootCmd]) -> usize {
    let wait = |c: &&RootCmd| matches!(c, RootCmd::Admin(Cmd::Wait { .. }));
    cmds.iter().filter(wait).count()
}

fn job(n: u128) -> Job {
    Job {
        id: uuid::Uuid::from_u128(n),
        kind: "thumbnail".into(),
        state: JobState::Dead,
        attempts: 5,
        max_attempts: 5,
        run_at: time::OffsetDateTime::UNIX_EPOCH,
        updated_at: time::OffsetDateTime::UNIX_EPOCH,
        last_error: Some("boom".into()),
    }
}

/// Answers the jobs request in flight with `rows` and `next`.
fn answer_jobs(state: &mut State, more: bool, rows: Vec<Job>, next: Option<&str>) -> Vec<RootCmd> {
    let page = Page {
        rows,
        next: next.map(str::to_owned),
    };
    let reply = Msg::Jobs(jobs::Msg::Loaded {
        request: state.jobs.load.request,
        more,
        result: Ok(page),
    });
    update(state, reply)
}

#[test]
fn a_new_filter_never_starts_a_second_polling_chain() {
    let (mut state, generation) = jobs_polling();
    // `f` five times while a request is in flight: one request at a time, the newest query.
    let cmds = deliver(&mut state, Screen::Jobs, action(Action::StateFilter));
    assert_eq!(loads(&cmds), 1);
    for _ in 0..4 {
        let cmds = deliver(&mut state, Screen::Jobs, action(Action::StateFilter));
        assert_eq!(loads(&cmds), 0, "never two requests at once");
    }
    // The answer to the first filter is dropped for the newest one.
    let cmds = answer_jobs(&mut state, false, Vec::new(), None);
    assert_eq!(loads(&cmds), 1, "{cmds:?}");
    let sent = cmds.iter().find_map(|c| match c {
        RootCmd::Admin(Cmd::Jobs(jobs::Cmd::Load { query, .. })) => Some(query.state),
        _ => None,
    });
    assert_eq!(sent, Some(None), "the fifth filter: every state");
    assert_eq!(waits(&cmds), 0, "the chain's timer is still pending");
    let cmds = answer_jobs(&mut state, false, Vec::new(), None);
    assert_eq!(waits(&cmds), 0, "still one chain");
    // The one timer fires: one load, and one timer after its answer.
    let cmds = deliver(
        &mut state,
        Screen::Jobs,
        action(Action::Poll(Screen::Jobs, generation)),
    );
    assert_eq!(loads(&cmds), 1);
    let cmds = answer_jobs(&mut state, false, Vec::new(), None);
    assert_eq!(waits(&cmds), 1);
}

#[test]
fn older_pages_pause_the_refresh_until_r() {
    let mut state = State::default();
    shown(&mut state, Screen::Jobs);
    let first: Vec<Job> = (1..=3).map(job).collect();
    let cmds = answer_jobs(&mut state, false, first, Some("p2"));
    let (_, generation) = wait_of(&cmds).unwrap();
    // To the end: the next page.
    let cmds = deliver(
        &mut state,
        Screen::Jobs,
        Delivery::Action(RootAction::Bottom),
    );
    assert_eq!(loads(&cmds), 1);
    let cmds = answer_jobs(&mut state, true, vec![job(4)], None);
    assert_eq!(waits(&cmds), 0, "paused");
    assert_eq!(state.jobs.list.rows().len(), 4);
    let cmds = deliver(
        &mut state,
        Screen::Jobs,
        action(Action::Poll(Screen::Jobs, generation)),
    );
    assert_eq!(loads(&cmds), 0, "a refresh would drop the second page");
    assert_eq!(state.jobs.list.rows().len(), 4);
    // `r` loads the first page again, and the refresh resumes.
    let cmds = deliver(&mut state, Screen::Jobs, action(Action::Reload));
    assert_eq!(loads(&cmds), 1);
    let cmds = answer_jobs(&mut state, false, (1..=3).map(job).collect(), Some("p2"));
    assert_eq!(waits(&cmds), 1);
}

#[test]
fn r_refreshes_at_most_once_per_second() {
    let (mut state, _) = jobs_polling();
    let cmds = deliver(&mut state, Screen::Jobs, action(Action::Reload));
    assert_eq!(loads(&cmds), 1);
    assert!(cmds.contains(&RootCmd::Admin(Cmd::Cooldown)));
    answer_jobs(&mut state, false, Vec::new(), None);
    let cmds = deliver(&mut state, Screen::Jobs, action(Action::Reload));
    assert!(cmds.is_empty(), "within the second: {cmds:?}");
    update(&mut state, Msg::Cooled);
    let cmds = deliver(&mut state, Screen::Jobs, action(Action::Reload));
    assert_eq!(loads(&cmds), 1);
}

#[test]
fn timers_sleep_then_post_to_the_right_place() {
    assert_eq!(
        timer(&Cmd::Cooldown),
        Some((COOLDOWN, RootMsg::Admin(Msg::Cooled)))
    );
    let poll = Cmd::Wait {
        screen: Screen::Jobs,
        generation: 3,
        after: Duration::from_secs(5),
    };
    let posted = RootMsg::Action(RootAction::Admin(Action::Poll(Screen::Jobs, 3)));
    assert_eq!(timer(&poll), Some((Duration::from_secs(5), posted)));
    let expire = RootMsg::Action(RootAction::Admin(Action::Expire(2)));
    assert_eq!(timer(&Cmd::Expire { generation: 2 }), Some((TICK, expire)));
    assert_eq!(
        timer(&Cmd::Jobs(jobs::Cmd::Requeue {
            job: uuid::Uuid::nil()
        })),
        None
    );
}

#[test]
fn a_refused_typed_confirmation_still_closes_after_a_minute() {
    let mut state = State::default();
    let tenant = uuid::Uuid::from_u128(7);
    let dialog = Dialog::typed(
        Screen::Keys,
        "Shred",
        Intent::ShredTenant(tenant),
        "Tenant ID",
        tenant.to_string(),
    );
    state.shared.open_typed(dialog);
    let generation = state.shared.timers;
    // Typed and submitted: the request is in flight.
    for c in tenant.to_string().chars() {
        deliver(
            &mut state,
            Screen::Form,
            Delivery::Action(RootAction::Type(c)),
        );
    }
    let sent = deliver(
        &mut state,
        Screen::Form,
        Delivery::Action(RootAction::Submit),
    );
    assert!(state.shared.dialog.as_ref().unwrap().busy, "{sent:?}");
    let cmds = deliver(&mut state, Screen::Form, action(Action::Expire(generation)));
    assert_eq!(
        cmds,
        [RootCmd::Admin(Cmd::Expire { generation })],
        "the timer goes on while busy"
    );
    // The server refuses it: the dialog stays open with the message.
    let refused = Msg::Keys(keys::Msg::Shredded {
        shred: crate::remote::admin::types::Shred::Tenant { confirm: tenant },
        result: Err(RemoteError::Unavailable { retry_after: None }),
    });
    update(&mut state, refused);
    assert!(state.shared.dialog.as_ref().is_some_and(|d| !d.busy));
    for _ in 1..IDLE_TICKS {
        let cmds = deliver(&mut state, Screen::Form, action(Action::Expire(generation)));
        assert_eq!(cmds, [RootCmd::Admin(Cmd::Expire { generation })]);
    }
    let cmds = deliver(&mut state, Screen::Form, action(Action::Expire(generation)));
    assert!(cmds.contains(&RootCmd::Action(RootAction::Back)));
    assert!(state.shared.dialog.is_none());
}

fn webhook(n: u128) -> crate::remote::admin::types::Webhook {
    crate::remote::admin::types::Webhook {
        id: uuid::Uuid::from_u128(n),
        owner: "dana".into(),
        target_url: format!("https://hooks.example.com/{n}"),
        kinds: Vec::new(),
        active: true,
        disabled_reason: None,
        failing_since: None,
    }
}

fn delivery_loads(cmds: &[RootCmd]) -> Vec<uuid::Uuid> {
    cmds.iter()
        .filter_map(|c| match c {
            RootCmd::Admin(Cmd::Webhooks(webhooks::Cmd::Deliveries { webhook, .. })) => {
                Some(*webhook)
            }
            _ => None,
        })
        .collect()
}

/// Answers the deliveries request in flight for `webhook`.
fn answer_deliveries(state: &mut State, webhook: uuid::Uuid) -> Vec<RootCmd> {
    let reply = webhooks::Msg::Deliveries {
        request: state.webhooks.deliveries_load.request,
        webhook,
        more: false,
        result: Ok(Page {
            rows: Vec::new(),
            next: None,
        }),
    };
    update(state, Msg::Webhooks(reply))
}

#[test]
fn moving_through_webhooks_keeps_one_deliveries_chain() {
    let mut state = State::default();
    shown(&mut state, Screen::Webhooks);
    let rows: Vec<_> = (1..=20).map(webhook).collect();
    let listed = webhooks::Msg::Loaded {
        request: state.webhooks.load.request,
        more: false,
        result: Ok(Page { rows, next: None }),
    };
    let cmds = update(&mut state, Msg::Webhooks(listed));
    assert_eq!(delivery_loads(&cmds), [uuid::Uuid::from_u128(1)]);
    let cmds = answer_deliveries(&mut state, uuid::Uuid::from_u128(1));
    let (_, generation) = wait_of(&cmds).unwrap();
    let mut timers = 1;
    let mut requests = 1;
    for _ in 2..=20 {
        let cmds = deliver(
            &mut state,
            Screen::Webhooks,
            Delivery::Action(RootAction::Down),
        );
        // Answered at once: each selection asks for its own deliveries.
        for id in delivery_loads(&cmds) {
            requests += 1;
            timers += waits(&answer_deliveries(&mut state, id));
        }
    }
    assert_eq!(requests, 20);
    assert_eq!(timers, 1, "one chain, whatever the selection");
    let cmds = deliver(
        &mut state,
        Screen::Webhooks,
        action(Action::Poll(Screen::Webhooks, generation)),
    );
    assert_eq!(delivery_loads(&cmds), [uuid::Uuid::from_u128(20)]);
}

#[test]
fn fast_moves_through_webhooks_send_one_request_at_a_time() {
    let mut state = State::default();
    shown(&mut state, Screen::Webhooks);
    let rows: Vec<_> = (1..=5).map(webhook).collect();
    let listed = webhooks::Msg::Loaded {
        request: state.webhooks.load.request,
        more: false,
        result: Ok(Page { rows, next: None }),
    };
    update(&mut state, Msg::Webhooks(listed));
    // Four moves while the first webhook's deliveries are in flight: no request.
    for _ in 0..4 {
        let cmds = deliver(
            &mut state,
            Screen::Webhooks,
            Delivery::Action(RootAction::Down),
        );
        assert!(delivery_loads(&cmds).is_empty(), "{cmds:?}");
    }
    // The stale answer is dropped for the selected webhook's.
    let cmds = answer_deliveries(&mut state, uuid::Uuid::from_u128(1));
    assert_eq!(delivery_loads(&cmds), [uuid::Uuid::from_u128(5)]);
    assert_eq!(waits(&cmds), 0);
}
