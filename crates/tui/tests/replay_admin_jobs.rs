//! Replay tests of Admin → Jobs on the demo fake (K9, C.1): the table with its state filter, a
//! requeue after confirmation, the error detail, a 403 that stops the refresh and re-reads the
//! caller's permissions, and that a hidden screen sends no further requests.
//! Snapshots: `tests/snapshots/admin_jobs/`.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod replay_admin;

use rustdrive_tui::caps::ADMIN_SCOPE;
use rustdrive_tui::keys::Key;
use rustdrive_tui::msg::Msg;
use rustdrive_tui::remote::RemoteError;
use rustdrive_tui::remote::admin::fake::AdminCall;
use rustdrive_tui::remote::admin::types::JobState;
use rustdrive_tui::remote::fake::Call;
use rustdrive_tui::screens::ScreenId;
use rustdrive_tui::screens::admin::Screen;

use self::replay_admin::{admin, demo, open, snapshot, start, tokio, wait_for_text, wait_until};

const JOBS: ScreenId = ScreenId::Admin(Screen::Jobs);

fn job_loads(calls: &[Call]) -> usize {
    calls
        .iter()
        .filter(|c| matches!(c, Call::Admin(AdminCall::ListJobs(_))))
        .count()
}

#[test]
fn the_queue_by_state_at_both_sizes() {
    let tokio = tokio();
    for (size, name) in [((80, 24), "all_80x24"), ((160, 48), "all_160x48")] {
        let fake = demo();
        let mut runtime = start(&fake, &tokio, admin(), size);
        open(&mut runtime, JOBS);
        wait_for_text(&mut runtime, "webhook.deliver");
        if size.0 == 160 {
            // A last error longer than the page ends in an ellipsis at the frame's edge.
            let text = runtime.screen_text().unwrap();
            let cut = text
                .lines()
                .find(|l| l.contains("POST https://ci.example.net/hook"))
                .unwrap();
            assert!(cut.trim_end().ends_with('…'), "{cut}");
        }
        snapshot(&mut runtime, "jobs", name);
    }
}

#[test]
fn f_filters_to_dead_jobs_and_enter_shows_the_error() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = start(&fake, &tokio, admin(), (100, 30));
    open(&mut runtime, JOBS);
    wait_for_text(&mut runtime, "webhook.deliver");
    runtime.press(Key::Char('f')).unwrap();
    let text = wait_for_text(&mut runtime, "state: dead");
    wait_until(&mut runtime, |s| !s.admin.jobs.load.loading);
    let text = runtime.screen_text().unwrap_or(text);
    assert!(!text.contains("running"), "{text}");
    snapshot(&mut runtime, "jobs", "dead_only");
    runtime.press(Key::Enter).unwrap();
    assert_eq!(runtime.state().modal, Some(ScreenId::Admin(Screen::Detail)));
    let text = runtime.screen_text().unwrap();
    assert!(
        text.contains("connection refused after 5 attempts"),
        "{text}"
    );
    snapshot(&mut runtime, "jobs", "error_detail");
}

#[test]
fn requeue_a_dead_job_after_confirming() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = start(&fake, &tokio, admin(), (100, 30));
    open(&mut runtime, JOBS);
    wait_for_text(&mut runtime, "webhook.deliver");
    runtime.press(Key::Char('f')).unwrap();
    wait_for_text(&mut runtime, "state: dead");
    wait_until(&mut runtime, |s| !s.admin.jobs.load.loading);
    let job = runtime.state().admin.jobs.list.selected().unwrap().clone();
    assert_eq!(job.state, JobState::Dead);
    runtime.press(Key::Char('R')).unwrap();
    assert_eq!(
        runtime.state().modal,
        Some(ScreenId::Admin(Screen::Confirm))
    );
    snapshot(&mut runtime, "jobs", "requeue_confirm");
    runtime.press(Key::Char('y')).unwrap();
    wait_for_text(&mut runtime, "Requeued the");
    assert_eq!(runtime.state().modal, None);
    assert!(
        fake.calls()
            .contains(&Call::Admin(AdminCall::RequeueJob(job.id)))
    );
    let stored = fake.jobs().into_iter().find(|j| j.id == job.id).unwrap();
    assert_eq!(stored.state, JobState::Queued);
    let shown = runtime
        .state()
        .admin
        .jobs
        .list
        .rows()
        .iter()
        .find(|j| j.id == job.id)
        .cloned();
    assert_eq!(shown.map(|j| j.state), Some(JobState::Queued));
    snapshot(&mut runtime, "jobs", "requeued");
}

#[test]
fn a_refused_requeue_stops_the_refresh_and_rereads_permissions() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = start(&fake, &tokio, admin(), (100, 30));
    open(&mut runtime, JOBS);
    wait_for_text(&mut runtime, "webhook.deliver");
    runtime.press(Key::Char('f')).unwrap();
    wait_for_text(&mut runtime, "state: dead");
    wait_until(&mut runtime, |s| !s.admin.jobs.load.loading);
    let job = runtime.state().admin.jobs.list.selected().unwrap().id;
    fake.fail(
        Call::Admin(AdminCall::RequeueJob(job)),
        RemoteError::Forbidden {
            message: "drive.admin.jobs was withdrawn".into(),
        },
    );
    runtime.press(Key::Char('R')).unwrap();
    runtime.press(Key::Char('y')).unwrap();
    // The dialog stays open with the server's message; nothing is retried.
    wait_for_text(&mut runtime, "drive.admin.jobs was withdrawn");
    assert_eq!(
        runtime.state().modal,
        Some(ScreenId::Admin(Screen::Confirm))
    );
    // The denial re-reads /v1/me; the frame is compared once its answer (no admin scope) landed.
    wait_until(&mut runtime, |s| {
        fake.calls().contains(&Call::Me) && !s.caps.scopes.contains(ADMIN_SCOPE)
    });
    snapshot(&mut runtime, "jobs", "refused_dialog");
    runtime.press(Key::Esc).unwrap();
    let text = wait_for_text(&mut runtime, "refresh stopped");
    assert!(text.contains("drive.admin.jobs was withdrawn"), "{text}");
    wait_until(&mut runtime, |_| fake.calls().contains(&Call::Me));
    assert!(runtime.state().admin.jobs.poll.stopped);
    snapshot(&mut runtime, "jobs", "refused");
}

#[test]
fn the_dead_jobs_alert_opens_jobs_filtered_to_dead() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = start(&fake, &tokio, admin(), (100, 30));
    open(&mut runtime, JOBS);
    wait_for_text(&mut runtime, "webhook.deliver");
    runtime.press(Key::Char('1')).unwrap();
    assert_eq!(runtime.state().page(), ScreenId::Home);
    let alerts = runtime.state().admin.alerts();
    let alert = alerts
        .iter()
        .find(|a| a.source == Screen::Jobs)
        .expect("an alert");
    assert_eq!(alert.text, "3 dead jobs");
    for action in alert.open.clone() {
        runtime.dispatch(Msg::Action(action)).unwrap();
    }
    assert_eq!(runtime.state().page(), JOBS);
    assert_eq!(
        runtime.state().admin.jobs.filter.state,
        Some(JobState::Dead)
    );
    wait_for_text(&mut runtime, "state: dead");
}

#[test]
fn a_hidden_screen_sends_no_more_requests() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = start(&fake, &tokio, admin(), (100, 30));
    open(&mut runtime, JOBS);
    wait_for_text(&mut runtime, "webhook.deliver");
    runtime.press(Key::Char('2')).unwrap();
    let before = job_loads(&fake.calls());
    // A refresh is due 5 s after the last answer; wait past it.
    let until = std::time::Instant::now() + std::time::Duration::from_millis(5_600);
    while std::time::Instant::now() < until {
        runtime.step(std::time::Duration::from_millis(20)).unwrap();
    }
    assert_eq!(job_loads(&fake.calls()), before);
    // Showing it again loads at once.
    runtime.press(Key::Char('4')).unwrap();
    wait_until(&mut runtime, |_| job_loads(&fake.calls()) > before);
}
