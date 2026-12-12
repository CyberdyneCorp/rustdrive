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
