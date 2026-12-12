//! Replay tests of Admin → Audit on the demo fake (K9, C.4): the log with a jump to a sequence,
//! verification with its busy line and verdict, a failed verification and its Home alert, the
//! anchoring panel, and an export to a named file in a temporary directory that never replaces
//! an existing file. Snapshots: `tests/snapshots/admin_audit/`.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod replay_admin;

use rustdrive_tui::keys::Key;
use rustdrive_tui::remote::admin::fake::AdminCall;
use rustdrive_tui::remote::admin::types::Verdict;
use rustdrive_tui::remote::fake::Call;
use rustdrive_tui::screens::ScreenId;
use rustdrive_tui::screens::admin::Screen;
use rustdrive_tui::screens::admin::audit::Export;

use self::replay_admin::{
    admin, clear, demo, open, snapshot, start, tokio, type_text, wait_for_text, wait_until,
};

const AUDIT: ScreenId = ScreenId::Admin(Screen::Audit);

#[test]
fn the_log_a_jump_and_a_passing_verification() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = start(&fake, &tokio, admin(), (100, 30));
    open(&mut runtime, AUDIT);
    wait_for_text(&mut runtime, "checkpoint 112");
    snapshot(&mut runtime, "audit", "log");
    runtime.press(Key::Char('J')).unwrap();
    type_text(&mut runtime, "100");
    runtime.press(Key::Enter).unwrap();
    wait_for_text(&mut runtime, "from sequence 100");
    wait_until(&mut runtime, |s| !s.admin.audit.load.loading);
    assert_eq!(runtime.state().admin.audit.list.rows()[0].seq, 100);
    assert!(
        fake.calls()
            .contains(&Call::Admin(AdminCall::AuditLog(Some(100))))
    );
    runtime.press(Key::Char('v')).unwrap();
    let text = wait_for_text(&mut runtime, "verified from the start");
    assert!(
        text.contains("120 entries and 7 checkpoints checked, through sequence 120"),
        "{text}"
    );
    snapshot(&mut runtime, "audit", "verified");
    let alerts = runtime.state().admin.alerts();
    assert!(
        alerts.iter().all(|a| a.source != Screen::Audit),
        "{alerts:?}"
    );
}

#[test]
fn a_failed_verification_is_shown_and_alerts_home() {
    let tokio = tokio();
    let fake = demo();
    fake.set_verdict(Verdict {
        ok: false,
        entries_checked: 57,
        checkpoints_checked: 3,
        checked_through: Some(57),
        first_failed_seq: Some(57),
        reason: Some("entry hash does not match its contents".into()),
        anchors: Some("failed, 2 checked, mismatched at [48]".into()),
    });
    let mut runtime = start(&fake, &tokio, admin(), (100, 30));
    open(&mut runtime, AUDIT);
    wait_for_text(&mut runtime, "checkpoint 112");
    runtime.press(Key::Char('v')).unwrap();
    let text = wait_for_text(&mut runtime, "FAILED at sequence 57");
    assert!(
        text.contains("entry hash does not match its contents"),
        "{text}"
    );
    snapshot(&mut runtime, "audit", "failed");
    let mut alerts = runtime.state().admin.alerts();
    alerts.retain(|a| a.source == Screen::Audit);
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert_eq!(alerts[0].text, "Audit verification failed at sequence 57");
    runtime.press(Key::Char('1')).unwrap();
    for action in alerts[0].open.clone() {
        runtime
            .dispatch(rustdrive_tui::msg::Msg::Action(action))
            .unwrap();
    }
    assert_eq!(runtime.state().page(), AUDIT);
}

#[test]
fn export_to_a_new_file_never_replacing_one() {
    let tokio = tokio();
    let fake = demo();
    let dir = std::env::temp_dir().join(format!("rustdrive-audit-export-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("audit.jsonl");
    let _ = std::fs::remove_file(&path);
    let mut runtime = start(&fake, &tokio, admin(), (100, 30));
    open(&mut runtime, AUDIT);
    wait_for_text(&mut runtime, "checkpoint 112");
    runtime.press(Key::Char('E')).unwrap();
    clear(&mut runtime);
    type_text(&mut runtime, path.to_str().unwrap());
    runtime.press(Key::Enter).unwrap();
    wait_for_text(&mut runtime, "Export finished.");
    let Some(Export::Done(done)) = runtime.state().admin.audit.export.clone() else {
        panic!("exported")
    };
    assert_eq!(done.lines, 120);
    let written = std::fs::read_to_string(&path).unwrap();
    assert_eq!(written.lines().count(), 120);
    assert_eq!(u64::try_from(written.len()).unwrap(), done.bytes);
    // Again to the same file: refused, the file unchanged.
    runtime.press(Key::Char('E')).unwrap();
    clear(&mut runtime);
    type_text(&mut runtime, path.to_str().unwrap());
    runtime.press(Key::Enter).unwrap();
    wait_until(&mut runtime, |s| {
        s.admin
            .shared
            .dialog
            .as_ref()
            .is_some_and(|d| d.error.is_some())
    });
    let error = runtime
        .state()
        .admin
        .shared
        .dialog
        .as_ref()
        .unwrap()
        .error
        .clone()
        .unwrap();
    assert!(error.contains("exists"), "{error}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), written);
    std::fs::remove_dir_all(&dir).unwrap();
}
