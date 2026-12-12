//! Replay tests of the activity feed on a headless Termite session and the fake remote: it
//! starts polling when the page is shown, lists readable events newest first, and a
//! `file_request.upload_received` notification appears within the polling interval.
//! Snapshots: `tests/snapshots/activity/`.
//!
//! The feed keeps polling while the TUI runs, so these tests wait for a state instead of for
//! every command to finish.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::time::{Duration, Instant};

use rustdrive_tui::keys::Key;
use rustdrive_tui::remote::fake::FakeRemote;
use rustdrive_tui::remote::fake::feed::{change, upload_received};
use rustdrive_tui::remote::{Remote, RemoteError};
use rustdrive_tui::runtime::Runtime;
use rustdrive_tui::screens::ScreenId;
use rustdrive_tui::state::State;
use rustdrive_tui::{StartAt, app};
use termite::testing::Snapshots;
use termite::{Session, Size, Theme};

const SETTLE: Duration = Duration::from_secs(10);

fn tokio() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap()
}

fn start(fake: &Arc<FakeRemote>, tokio: &tokio::runtime::Runtime) -> Runtime {
    let session = Session::headless(Size::new(90, 10), Theme::default()).unwrap();
    let (state, start) = app::signed_in(StartAt::Files);
    let remote = Arc::clone(fake) as Arc<dyn Remote>;
    let mut runtime = Runtime::new(session, state, remote, tokio.handle().clone()).unwrap();
    for msg in start {
        runtime.dispatch(msg).unwrap();
    }
    runtime.settle(SETTLE).unwrap();
    runtime
}

/// Steps the runtime until `done` holds for its state.
fn wait_until(runtime: &mut Runtime, done: impl Fn(&State) -> bool) {
    let deadline = Instant::now() + SETTLE;
    while !done(runtime.state()) {
        assert!(
            Instant::now() < deadline,
            "timed out: {:?}",
            runtime.state().activity
        );
        runtime.step(Duration::from_millis(5)).unwrap();
    }
}

fn events(state: &State) -> usize {
    state.activity.events.len()
}

fn snapshot(runtime: &mut Runtime, name: &str) {
    let snapshots = Snapshots::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/snapshots/activity"
    ));
    snapshots.assert(&mut runtime.draw().unwrap(), name);
}

#[test]
fn a_file_request_upload_shows_as_a_notification() {
    let tokio = tokio();
    let fake = Arc::new(FakeRemote::with_root("My Drive"));
    fake.push_activity(change("file.created", "plan.md", 9 * 60));
    fake.push_unreadable_activity(change("file.created", "salaries.xlsx", 9 * 60 + 5));
    let mut runtime = start(&fake, &tokio);
    runtime.press(Key::Char('3')).unwrap();
    assert_eq!(runtime.state().page(), ScreenId::Activity);
    wait_until(&mut runtime, |s| events(s) == 1);

    // Someone uploads through the caller's file request while the feed is open.
    fake.push_activity(upload_received(
        "receipts.pdf",
        "Dana",
        182_000,
        9 * 60 + 30,
    ));
    wait_until(&mut runtime, |s| events(s) == 2);
    let text = runtime.screen_text().unwrap();
    assert!(
        text.contains("> 2026-01-01 09:30  Upload received: receipts.pdf (177.7 KiB) from Dana"),
        "{text}"
    );
    assert!(!text.contains("salaries"), "{text}");
    snapshot(&mut runtime, "upload_received");
}

#[test]
fn polling_starts_only_once_and_survives_page_switches() {
    let tokio = tokio();
    let fake = Arc::new(FakeRemote::with_root("My Drive"));
    let mut runtime = start(&fake, &tokio);
    runtime.press(Key::Char('3')).unwrap();
    let chain = runtime.state().activity.polling;
    assert!(chain.is_some());
    runtime.press(Key::Char('1')).unwrap();
    fake.push_activity(change("file.created", "while-away.txt", 1));
    runtime.press(Key::Char('3')).unwrap();
    assert_eq!(runtime.state().activity.polling, chain);
    wait_until(&mut runtime, |s| events(s) == 1);
}

#[test]
fn an_ended_session_stops_the_feed() {
    let tokio = tokio();
    let fake = Arc::new(FakeRemote::with_root("My Drive"));
    fake.fail(
        rustdrive_tui::remote::fake::Call::NextActivity,
        RemoteError::Unauthenticated,
    );
    let mut runtime = start(&fake, &tokio);
    runtime.press(Key::Char('3')).unwrap();
    wait_until(&mut runtime, |s| s.page() == ScreenId::Login);
    runtime.settle(SETTLE).unwrap();
    assert_eq!(runtime.state().activity.polling, None);
}
