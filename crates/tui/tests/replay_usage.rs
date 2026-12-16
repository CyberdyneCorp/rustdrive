//! Replay tests of the storage figures (quotas tasks 5.3 and 5.4): the Files status line and
//! Home's tile without a limit, at 85 % and at 100 %, an upload the quota refuses, and Admin →
//! Usage with its caps. Snapshots: `tests/snapshots/admin_usage/`.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod replay_admin;

use std::path::Path;
use std::sync::Arc;

use rustdrive_tui::keys::Key;
use rustdrive_tui::nav::{Route, Section};
use rustdrive_tui::remote::admin::fake::AdminCall;
use rustdrive_tui::remote::fake::{Call, FakeRemote, LOCAL_HOME};
use rustdrive_tui::remote::{QuotaRefusal, QuotaScope, RemoteError, StorageUsage, UsageFigure};
use rustdrive_tui::runtime::Runtime;
use rustdrive_tui::screens::ScreenId;
use rustdrive_tui::screens::admin::{Screen, TABS};
use rustdrive_tui::screens::queue::Status;
use rustdrive_tui::{StartAt, app};

use self::replay_admin::{
    SETTLE, admin, demo, field_error, open, snapshot, start, tokio, type_text, wait_for_text,
    webhook_member,
};

const GIB: u64 = 1 << 30;

fn figure(used: u64, limit: Option<u64>, level: u8) -> UsageFigure {
    UsageFigure {
        used: used * GIB,
        pending: 0,
        limit: limit.map(|l| l * GIB),
        level,
    }
}

/// The states of the figures: the snapshot's suffix, the organization's and what is shown.
fn states() -> [(&'static str, UsageFigure, &'static str, &'static str); 3] {
    [
        (
            "no_limit",
            figure(30, None, 0),
            "Storage: 4.0 GiB used",
            "no limit",
        ),
        (
            "85",
            figure(85, Some(100), 80),
            "Storage: 85.0 GiB of 100.0 GiB (85 %) · nearly full",
            "▲ Nearly full",
        ),
        (
            "100",
            figure(100, Some(100), 100),
            "Storage: 100.0 GiB of 100.0 GiB (100 %) · full",
            "! Exceeded",
        ),
    ]
}

fn usage(tenant: UsageFigure) -> StorageUsage {
    StorageUsage {
        tenant,
        caller: figure(4, None, 0),
        plan: Some("pro".into()),
        enforced: true,
    }
}

/// The signed-in console on Files.
fn files(fake: &Arc<FakeRemote>, tokio: &tokio::runtime::Runtime) -> Runtime {
    let mut runtime = start(fake, tokio, admin(), (120, 24));
    let (_, start) = app::signed_in(StartAt::Files);
    runtime.press(Key::Char('2')).unwrap();
    for msg in start {
        runtime.dispatch(msg).unwrap();
    }
    runtime.settle(SETTLE).unwrap();
    runtime
}

#[test]
fn the_files_status_line_shows_each_state() {
    let tokio = tokio();
    for (name, tenant, line, _) in states() {
        let fake = demo();
        fake.set_usage(usage(tenant));
        let mut runtime = files(&fake, &tokio);
        wait_for_text(&mut runtime, line);
        snapshot(&mut runtime, "usage", &format!("files_{name}"));
    }
}

#[test]
fn the_home_tile_shows_each_state_to_a_member_at_both_sizes() {
    let tokio = tokio();
    for (name, tenant, _, shown) in states() {
        for size in [(160, 48), (80, 24)] {
            let fake = demo();
            fake.set_usage(usage(tenant));
            let mut runtime = start(&fake, &tokio, webhook_member(), size);
            runtime
                .advance(std::time::Duration::from_millis(300))
                .unwrap();
            wait_for_text(&mut runtime, shown);
            runtime.settle(SETTLE).unwrap();
            snapshot(&mut runtime, "usage", &format!("home_{name}_{}", size.0));
        }
    }
}

#[test]
fn a_refused_upload_fails_with_its_scope_and_starts_no_retry() {
    let tokio = tokio();
    let fake = Arc::new(FakeRemote::with_root("My Drive"));
    let source = fake.add_local_file(Path::new(LOCAL_HOME), "big.iso", 2 * GIB);
    fake.set_usage(usage(figure(99, Some(100), 95)));
    let mut runtime = files(&fake, &tokio);
    for key in [Key::Tab, Key::Char('c'), Key::Char('2'), Key::Char(']')] {
        runtime.press(key).unwrap();
        runtime.settle(SETTLE).unwrap();
    }
    runtime
        .advance(std::time::Duration::from_secs(120))
        .unwrap();
    runtime.settle(SETTLE).unwrap();
    let refused = RemoteError::QuotaExceeded(QuotaRefusal {
        scope: Some(QuotaScope::Tenant),
        free: Some(GIB),
    });
    assert_eq!(
        runtime.state().queue.items[0].status,
        Status::Failed(refused)
    );
    let starts = fake
        .calls()
        .into_iter()
        .filter(|call| matches!(call, Call::StartUpload { source: s, .. } if *s == source));
    assert_eq!(starts.count(), 1, "no retry");
    wait_for_text(&mut runtime, "quota exceeded (tenant): 1.0 GiB free");
    snapshot(&mut runtime, "usage", "upload_refused");
}

#[test]
fn an_admin_sets_and_clears_a_cap_and_refreshes_the_plan() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = start(&fake, &tokio, admin(), (160, 48));
    open(&mut runtime, ScreenId::Admin(Screen::Usage));
    let text = wait_for_text(&mut runtime, "carol");
    for shown in ["62.0 GiB of 100.0 GiB (62 %)", "pro", "exceeded"] {
        assert!(text.contains(shown), "{shown}: {text}");
    }
    snapshot(&mut runtime, "usage", "admin");

    runtime.press(Key::Char('e')).unwrap();
    type_text(&mut runtime, "20");
    runtime.press(Key::Enter).unwrap();
    let error = field_error(&runtime, 0).expect("a unit is needed");
    assert!(error.contains("20 GB"), "{error}");
    type_text(&mut runtime, " GB");
    runtime.press(Key::Enter).unwrap();
    let text = wait_for_text(&mut runtime, "Set the cap of dana.");
    assert!(text.contains("18.6 GiB"), "20 GB in binary units: {text}");
    let set = AdminCall::SetCap("dana".into(), 20_000_000_000);
    assert!(fake.calls().contains(&Call::Admin(set)));

    runtime.press(Key::Char('x')).unwrap();
    runtime.press(Key::Char('y')).unwrap();
    wait_for_text(&mut runtime, "Cleared the cap of dana.");
    assert_eq!(fake.user_usage()[0].cap, None);

    runtime.press(Key::Char('p')).unwrap();
    wait_for_text(&mut runtime, "Plan sync queued");
    assert!(fake.calls().contains(&Call::Admin(AdminCall::RefreshPlan)));
}

#[test]
fn a_member_is_not_offered_usage_and_asks_no_admin_endpoint() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = start(&fake, &tokio, webhook_member(), (160, 48));
    let tab = TABS.iter().position(|t| t.title == "Usage").unwrap();
    let route = Route {
        section: Section::Admin,
        tab,
    };
    runtime.press(Key::Char('4')).unwrap();
    let first = runtime.state().page();
    loop {
        assert_ne!(runtime.state().route, route);
        runtime.press(Key::Char(']')).unwrap();
        if runtime.state().page() == first {
            break;
        }
    }
    let text = runtime.screen_text().unwrap();
    assert!(!text.contains("Usage"), "{text}");
    let asked = fake.calls().into_iter().any(|call| {
        matches!(
            call,
            Call::Admin(AdminCall::UsageOverview | AdminCall::ListUserUsage)
        )
    });
    assert!(!asked);
}
