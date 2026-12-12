//! Frame budget (task B.11): a key press on Home and on a 500-row folder, update, view and
//! render together, at 200×60, stays within 8 ms (90th percentile of 20 frames; the slowest
//! within 32 ms) in a release build (`cargo test --release
//! --test frame_budget`) and under a second in a debug one, where it only guards against a
//! pathological slowdown. Listings keep at most 2,000 rows (`ui::TABLE_CAP`).

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::time::{Duration, Instant};

use rustdrive_tui::keys::Key;
use rustdrive_tui::remote::fake::FakeRemote;
use rustdrive_tui::runtime::Runtime;
use rustdrive_tui::ui::TABLE_CAP;
use rustdrive_tui::{StartAt, app};
use termite::{Session, Size};

const SETTLE: Duration = Duration::from_secs(10);
const PRESSES: u32 = 20;

fn budget() -> Duration {
    if cfg!(debug_assertions) {
        Duration::from_secs(1)
    } else {
        Duration::from_millis(8)
    }
}

fn start(fake: FakeRemote, at: StartAt, tokio: &tokio::runtime::Runtime) -> Runtime {
    fake.grant_everything();
    let session = Session::headless(Size::new(200, 60), termite::Theme::default()).unwrap();
    let (mut state, start) = app::signed_in(at);
    state.display.reduced_motion = true;
    let remote = Arc::new(fake) as Arc<dyn rustdrive_tui::remote::Remote>;
    let mut runtime = Runtime::new(session, state, remote, tokio.handle().clone()).unwrap();
    for msg in start {
        runtime.dispatch(msg).unwrap();
    }
    runtime.settle(SETTLE).unwrap();
    runtime.advance(Duration::from_millis(300)).unwrap();
    runtime.settle(SETTLE).unwrap();
    runtime
}

/// The frame times of [`PRESSES`] presses of `j` then `k`, each drawn, fastest first.
fn frame_times(runtime: &mut Runtime) -> Vec<Duration> {
    let mut times: Vec<Duration> = (0..PRESSES)
        .map(|index| {
            let key = if index % 2 == 0 { 'j' } else { 'k' };
            let started = Instant::now();
            runtime.press(Key::Char(key)).unwrap();
            runtime.draw().unwrap();
            started.elapsed()
        })
        .collect();
    times.sort();
    times
}

/// The 90th percentile stays within the budget; the slowest frame within four budgets, so one
/// scheduler hiccup on a shared CI runner does not fail the run while a real regression does.
fn assert_within_budget(runtime: &mut Runtime) {
    let times = frame_times(runtime);
    let p90 = times[times.len() * 9 / 10 - 1];
    let slowest = times[times.len() - 1];
    assert!(p90 <= budget(), "p90 {p90:?} of {times:?}");
    assert!(slowest <= budget() * 4, "slowest {slowest:?} of {times:?}");
}

fn tokio() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

#[test]
fn home_renders_within_the_budget() {
    let tokio = tokio();
    let mut runtime = start(FakeRemote::demo(), StartAt::Home, &tokio);
    assert!(runtime.screen_text().unwrap().contains("Recent files"));
    assert_within_budget(&mut runtime);
}

#[test]
fn a_500_row_folder_renders_within_the_budget() {
    let tokio = tokio();
    let fake = FakeRemote::with_root("My Drive");
    for index in 0..500 {
        fake.add_file(fake.root_id(), &format!("file-{index:04}.txt"), 1024);
    }
    let mut runtime = start(fake, StartAt::Files, &tokio);
    assert_eq!(runtime.state().browser.entries.len(), 500);
    assert_within_budget(&mut runtime);
}

#[test]
fn a_listing_keeps_at_most_2000_rows_and_says_so() {
    let tokio = tokio();
    let fake = FakeRemote::with_root("My Drive");
    for index in 0..TABLE_CAP + 5 {
        fake.add_file(fake.root_id(), &format!("f{index:05}"), 1);
    }
    let mut runtime = start(fake, StartAt::Files, &tokio);
    assert_eq!(runtime.state().browser.entries.len(), TABLE_CAP);
    assert_eq!(runtime.state().browser.hidden, 5);
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("first 2,000 of 2,005"), "{text}");
    assert_within_budget(&mut runtime);
}
