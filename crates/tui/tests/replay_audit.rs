//! Replay tests of the admin audit-verify modal on a headless Termite session and the fake
//! remote: an admin runs it from the palette and sees a failure at a given sequence; a refusal
//! by the server is shown in the modal. Snapshots: `tests/snapshots/audit/`.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::time::Duration;

use rustdrive_tui::keys::{AUDIT_PERMISSION, Key};
use rustdrive_tui::remote::fake::{Call, FakeRemote};
use rustdrive_tui::remote::{AuditReport, Remote, RemoteError};
use rustdrive_tui::runtime::Runtime;
use rustdrive_tui::screens::ScreenId;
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

/// An admin's TUI on the demo drive.
fn start(fake: &Arc<FakeRemote>, tokio: &tokio::runtime::Runtime) -> Runtime {
    let session = Session::headless(Size::new(80, 10), Theme::default()).unwrap();
    let (state, start) = app::signed_in(StartAt::Files);
    // The permission comes from `GET /v1/me`, which the start asks.
    fake.grant_permission(AUDIT_PERMISSION);
    let remote = Arc::clone(fake) as Arc<dyn Remote>;
    let mut runtime = Runtime::new(session, state, remote, tokio.handle().clone()).unwrap();
    for msg in start {
        runtime.dispatch(msg).unwrap();
    }
    runtime.settle(SETTLE).unwrap();
    runtime
}

/// `:audit` Enter, then waits for the verification.
fn verify(runtime: &mut Runtime) {
    for c in ":audit".chars() {
        runtime.press(Key::Char(c)).unwrap();
    }
    runtime.press(Key::Enter).unwrap();
    assert_eq!(runtime.state().modal, Some(ScreenId::Audit));
    runtime.settle(SETTLE).unwrap();
}

fn snapshot(runtime: &mut Runtime, name: &str) {
    let snapshots = Snapshots::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/snapshots/audit"
    ));
    snapshots.assert(&mut runtime.draw().unwrap(), name);
}

#[test]
fn a_failure_names_the_first_bad_sequence() {
    let tokio = tokio();
    let fake = Arc::new(FakeRemote::demo());
    fake.set_audit_report(AuditReport {
        ok: false,
        entries_checked: 41,
        checkpoints_checked: 2,
        checked_through: Some(41),
        first_failed_seq: Some(42),
        reason: Some("entry hash does not match its contents".into()),
    });
    let mut runtime = start(&fake, &tokio);
    verify(&mut runtime);
    assert!(fake.calls().contains(&Call::VerifyAudit));
    let text = runtime.screen_text().unwrap();
    assert!(
        text.contains("Verification FAILED at sequence 42."),
        "{text}"
    );
    snapshot(&mut runtime, "failure_at_seq_42");
}

#[test]
fn a_pass_is_reported() {
    let tokio = tokio();
    let fake = Arc::new(FakeRemote::demo());
    let mut runtime = start(&fake, &tokio);
    verify(&mut runtime);
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("The audit log verified."), "{text}");
}

#[test]
fn a_refusal_by_the_server_is_shown_in_the_modal() {
    let tokio = tokio();
    let fake = Arc::new(FakeRemote::demo());
    fake.fail(
        Call::VerifyAudit,
        RemoteError::Forbidden {
            message: "drive.admin.audit is required".into(),
        },
    );
    let mut runtime = start(&fake, &tokio);
    verify(&mut runtime);
    let text = runtime.screen_text().unwrap();
    assert!(
        text.contains("Verification did not run: permission denied: drive.admin.audit is required"),
        "{text}"
    );
    assert_eq!(runtime.state().modal, Some(ScreenId::Audit));
}
