//! Replay tests of Home, the dashboard (task B.6), on a headless Termite session and the fake
//! remote: what a member, an admin and an operator see, a failing tile, and alerts that open
//! their screen. Snapshots in `tests/snapshots/home/`, in every theme.
//!
//! Set `RUSTDRIVE_TUI_SHOTS=<dir>` to also write each snapshot's frame there as SVG.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::time::Duration;

use rustdrive_tui::caps::ADMIN_SCOPE;
use rustdrive_tui::keys::{Action, Key};
use rustdrive_tui::remote::admin::types::JobState;
use rustdrive_tui::remote::fake::{Call, FakeRemote};
use rustdrive_tui::remote::{AuditReport, RemoteError};
use rustdrive_tui::runtime::Runtime;
use rustdrive_tui::screens::ScreenId;
use rustdrive_tui::screens::admin;
use rustdrive_tui::screens::home::{self, TileId};
use rustdrive_tui::theme::Theme;
use rustdrive_tui::{StartAt, app};
use termite::testing::Snapshots;
use termite::{Session, Size};

const SETTLE: Duration = Duration::from_secs(10);

fn tokio() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

fn start(
    fake: &Arc<FakeRemote>,
    tokio: &tokio::runtime::Runtime,
    size: Size,
    theme: Theme,
) -> Runtime {
    let session = Session::headless(size, termite::Theme::default()).unwrap();
    let (mut state, start) = app::demo(StartAt::Home);
    state.display.theme = theme;
    state.display.reduced_motion = true;
    let remote = Arc::clone(fake) as Arc<dyn rustdrive_tui::remote::Remote>;
    let mut runtime = Runtime::new(session, state, remote, tokio.handle().clone()).unwrap();
    for msg in start {
        runtime.dispatch(msg).unwrap();
    }
    runtime.settle(SETTLE).unwrap();
    // The clock's first ticks load the tiles; the feed's events arrive in the background.
    runtime.advance(Duration::from_millis(300)).unwrap();
    runtime.settle(SETTLE).unwrap();
    wait_until(&mut runtime, |r| r.state().activity.events.len() >= 2);
    runtime
}

fn wait_until(runtime: &mut Runtime, done: impl Fn(&Runtime) -> bool) {
    for _ in 0..400 {
        if done(runtime) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
        runtime.step(Duration::ZERO).unwrap();
    }
    panic!("timed out: {:?}", runtime.state().activity.events.len());
}

fn snapshot(runtime: &mut Runtime, name: &str) {
    let mut frame = runtime.draw().unwrap();
    if let Ok(dir) = std::env::var("RUSTDRIVE_TUI_SHOTS") {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(format!("{dir}/home-{name}.svg"), frame.snapshot_svg()).unwrap();
    }
    let snapshots = Snapshots::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/snapshots/home"));
    snapshots.assert(&mut frame, name);
}

fn member() -> Arc<FakeRemote> {
    Arc::new(FakeRemote::demo())
}

fn admin() -> Arc<FakeRemote> {
    let fake = FakeRemote::demo();
    fake.grant_role("admin");
    fake.grant_permission("drive.admin.jobs");
    fake.grant_permission("drive.admin.keys");
    fake.grant_permission("drive.admin.audit");
    fake.grant_scope(ADMIN_SCOPE);
    Arc::new(fake)
}

fn operator() -> Arc<FakeRemote> {
    let fake = FakeRemote::demo();
    fake.grant_everything();
    Arc::new(fake)
}

fn wide() -> Size {
    Size::new(160, 48)
}

fn admin_calls(fake: &FakeRemote) -> usize {
    fake.calls()
        .iter()
        .filter(|c| matches!(c, Call::Admin(_) | Call::Operator(_)))
        .count()
}

#[test]
fn a_member_sees_recent_files_activity_and_throughput_and_no_admin_tile() {
    let tokio = tokio();
    let fake = member();
    let mut runtime = start(&fake, &tokio, wide(), Theme::Dark);
    let text = runtime.screen_text().unwrap();
    for shown in [
        "Recent files",
        "Activity",
        "Throughput",
        "Alerts",
        "README.md",
    ] {
        assert!(text.contains(shown), "{shown}: {text}");
    }
    for hidden in ["Jobs", "Keys", "Install", "4 Admin", "5 Operator"] {
        assert!(!text.contains(hidden), "{hidden}: {text}");
    }
    assert_eq!(admin_calls(&fake), 0, "no admin request for a member");
    // The demo's history: an hour of feed events (67, and the feed's own 2) and a running upload.
    assert!(text.contains("69 events in the last hour"), "{text}");
    assert!(text.contains("↑ 1.3 MiB/s"), "{text}");
    snapshot(&mut runtime, "member_dark");
}

#[test]
fn an_admin_sees_jobs_and_keys_and_their_alerts() {
    let tokio = tokio();
    let fake = admin();
    let mut runtime = start(&fake, &tokio, wide(), Theme::Light);
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("3 dead"), "{text}");
    assert!(text.contains("KEK v3"), "{text}");
    assert!(text.contains("3 dead jobs"), "the alert: {text}");
    assert!(!text.contains("Install"), "{text}");
    snapshot(&mut runtime, "admin_light");
}

#[test]
fn an_operator_sees_the_install() {
    let tokio = tokio();
    let fake = operator();
    let mut runtime = start(&fake, &tokio, wide(), Theme::HighContrast);
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("2/3 shards ready"), "{text}");
    assert!(text.contains("shard s3 did not answer (timeout)"), "{text}");
    assert!(text.contains("2 dead (install)"), "{text}");
    assert!(text.contains("Jobs · this organization"), "{text}");
    snapshot(&mut runtime, "operator_high_contrast");
}

#[test]
fn every_theme_draws_home_at_both_sizes() {
    let tokio = tokio();
    for theme in Theme::ALL {
        for (size, name) in [(wide(), "160x48"), (Size::new(80, 24), "80x24")] {
            let mut runtime = start(&operator(), &tokio, size, theme);
            snapshot(&mut runtime, &format!("{}_{name}", theme.name()));
        }
    }
}

#[test]
fn an_admin_without_the_admin_scope_sees_locked_tiles_and_sends_nothing() {
    let tokio = tokio();
    let fake = FakeRemote::demo();
    fake.grant_permission("drive.admin.jobs");
    let fake = Arc::new(fake);
    let mut runtime = start(&fake, &tokio, wide(), Theme::Dark);
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("Locked"), "{text}");
    assert!(text.contains("rustdrive login --admin"), "{text}");
    assert_eq!(admin_calls(&fake), 0);
}

#[test]
fn a_failing_tile_shows_its_own_error_and_an_alert() {
    let tokio = tokio();
    let fake = admin();
    fake.fail(
        Call::Admin(rustdrive_tui::remote::admin::fake::AdminCall::JobsHealth),
        RemoteError::Unavailable { retry_after: None },
    );
    let mut runtime = start(&fake, &tokio, wide(), Theme::Dark);
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("! service unavailable · retrying"), "{text}");
    assert!(text.contains("Jobs: service unavailable"), "{text}");
    // The other tiles load regardless.
    assert!(text.contains("KEK v3"), "{text}");
    assert!(runtime.state().home.jobs.error.is_some());
    let alerts = home::alerts(runtime.state());
    assert!(
        alerts
            .iter()
            .any(|a| a.source == TileId::Jobs.title() && a.opens == Action::RefreshNow),
        "the alert names its source and Enter retries: {alerts:?}"
    );
}

#[test]
fn enter_on_the_dead_jobs_alert_opens_admin_jobs() {
    let tokio = tokio();
    let fake = admin();
    let mut runtime = start(&fake, &tokio, wide(), Theme::Dark);
    let first = home::alerts(runtime.state()).remove(0);
    assert_eq!((first.source, first.text.as_str()), ("Jobs", "3 dead jobs"));
    runtime.press(Key::Enter).unwrap();
    // Admin → Jobs keeps polling while shown, so step until it has its rows instead of
    // settling.
    runtime.step(std::time::Duration::from_millis(50)).unwrap();
    let jobs = admin::TABS.iter().find(|tab| tab.title == "Jobs");
    assert_eq!(Some(runtime.state().page()), jobs.map(|tab| tab.screen));
    let query = &runtime.state().admin.jobs.filter;
    assert_eq!(
        query.state,
        Some(JobState::Dead),
        "Jobs opens filtered to dead jobs"
    );
}

#[test]
fn enter_on_an_alert_opens_its_screen() {
    let tokio = tokio();
    let fake = admin();
    fake.set_audit_report(AuditReport {
        ok: false,
        entries_checked: 41,
        first_failed_seq: Some(42),
        ..AuditReport::default()
    });
    let mut runtime = start(&fake, &tokio, wide(), Theme::Dark);
    // Verify the audit log from the palette, then come back to Home.
    for key in [Key::Char(':')]
        .into_iter()
        .chain("verify".chars().map(Key::Char))
        .chain([Key::Enter])
    {
        runtime.press(key).unwrap();
    }
    runtime.settle(SETTLE).unwrap();
    runtime.press(Key::Esc).unwrap();
    assert_eq!(runtime.state().modal, None);
    let text = runtime.screen_text().unwrap();
    assert!(
        text.contains("audit verification failed at entry 42"),
        "{text}"
    );
    // Dead jobs come first, then the failed verification: Enter opens the audit modal again.
    runtime.press(Key::Char('j')).unwrap();
    runtime.press(Key::Enter).unwrap();
    runtime.settle(SETTLE).unwrap();
    assert_eq!(runtime.state().modal, Some(ScreenId::Audit));
}

#[test]
fn a_click_on_an_alert_opens_its_screen() {
    let tokio = tokio();
    let fake = admin();
    fake.set_audit_report(AuditReport {
        ok: false,
        first_failed_seq: Some(7),
        ..AuditReport::default()
    });
    let mut runtime = start(&fake, &tokio, wide(), Theme::Dark);
    runtime.press(Key::Char(':')).unwrap();
    for c in "verify".chars() {
        runtime.press(Key::Char(c)).unwrap();
    }
    runtime.press(Key::Enter).unwrap();
    runtime.settle(SETTLE).unwrap();
    runtime.press(Key::Esc).unwrap();
    let text = runtime.screen_text().unwrap();
    let (row, line) = text
        .lines()
        .enumerate()
        .find(|(_, l)| l.contains("audit verification failed"))
        .expect("the alert row");
    let column = line.find("audit verification").unwrap();
    runtime
        .click(u16::try_from(column).unwrap(), u16::try_from(row).unwrap())
        .unwrap();
    runtime.settle(SETTLE).unwrap();
    assert_eq!(runtime.state().modal, Some(ScreenId::Audit));
}

#[test]
fn ctrl_r_reloads_the_tiles_at_most_once_a_second() {
    let tokio = tokio();
    let fake = admin();
    let mut runtime = start(&fake, &tokio, wide(), Theme::Dark);
    let before = admin_calls(&fake);
    runtime.press(Key::Ctrl('r')).unwrap();
    runtime.settle(SETTLE).unwrap();
    let after = admin_calls(&fake);
    assert_eq!(after, before + 2, "jobs and keys again");
    runtime.press(Key::Ctrl('r')).unwrap();
    runtime.settle(SETTLE).unwrap();
    assert_eq!(admin_calls(&fake), after, "within a second: nothing");
}

#[test]
fn an_idle_home_asks_for_nothing_between_refreshes() {
    let tokio = tokio();
    let fake = admin();
    let mut runtime = start(&fake, &tokio, wide(), Theme::Dark);
    let before = admin_calls(&fake);
    runtime.advance(Duration::from_secs(5)).unwrap();
    runtime.settle(SETTLE).unwrap();
    assert_eq!(admin_calls(&fake), before);
    // Past the jobs interval (30 s) they load again.
    runtime.advance(Duration::from_secs(30)).unwrap();
    runtime.settle(SETTLE).unwrap();
    assert!(admin_calls(&fake) > before);
}
