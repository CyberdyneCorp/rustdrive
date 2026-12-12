//! Replay tests of the command palette (`:`) on a headless Termite session and the fake
//! remote: `:share` Enter opens the share form for the node selected in the browser, and the
//! audit-verify action is listed only for a caller whose `GET /v1/me` grants
//! `drive.admin.audit`. Snapshots: `tests/snapshots/palette/`.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::time::Duration;

use rustdrive_tui::keys::{AUDIT_PERMISSION, Key};
use rustdrive_tui::remote::Remote;
use rustdrive_tui::remote::fake::FakeRemote;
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

/// The TUI signed in on the demo drive, for a caller whose `GET /v1/me` grants `permissions`.
fn start(tokio: &tokio::runtime::Runtime, permissions: &[&str]) -> Runtime {
    let session = Session::headless(Size::new(80, 16), Theme::default()).unwrap();
    let (state, start) = app::signed_in(StartAt::Files);
    let fake = FakeRemote::demo();
    for permission in permissions {
        fake.grant_permission(permission);
    }
    let remote: Arc<dyn Remote> = Arc::new(fake);
    let mut runtime = Runtime::new(session, state, remote, tokio.handle().clone()).unwrap();
    for msg in start {
        runtime.dispatch(msg).unwrap();
    }
    runtime.settle(SETTLE).unwrap();
    runtime
}

fn type_text(runtime: &mut Runtime, text: &str) {
    for c in text.chars() {
        runtime.press(Key::Char(c)).unwrap();
    }
}

fn snapshot(runtime: &mut Runtime, name: &str) {
    let snapshots = Snapshots::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/snapshots/palette"
    ));
    snapshots.assert(&mut runtime.draw().unwrap(), name);
}

#[test]
fn share_from_the_palette_opens_the_share_form_for_the_selected_node() {
    let tokio = tokio();
    let mut runtime = start(&tokio, &[]);
    // projects/, photos/, README.md: select the file.
    type_text(&mut runtime, "jj");
    type_text(&mut runtime, ":share");
    snapshot(&mut runtime, "share_listed");
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("> s                Share"), "{text}");

    runtime.press(Key::Enter).unwrap();
    let state = runtime.state();
    assert_eq!(state.modal, Some(ScreenId::Share));
    let target = state
        .share
        .target
        .as_ref()
        .expect("the share form has a node");
    assert_eq!(target.name, "README.md");
    // The form loads the node's grants and links before it shows them.
    runtime.settle(SETTLE).unwrap();
    snapshot(&mut runtime, "share_form_open");
}

#[test]
fn audit_verify_is_not_listed_for_a_member() {
    let tokio = tokio();
    let mut runtime = start(&tokio, &[]);
    type_text(&mut runtime, ":audit");
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("No matching command."), "{text}");
    assert!(!text.contains("Verify the audit log"), "{text}");
    snapshot(&mut runtime, "member_audit");
}

#[test]
fn audit_verify_is_listed_for_an_admin() {
    let tokio = tokio();
    let mut runtime = start(&tokio, &[AUDIT_PERMISSION]);
    type_text(&mut runtime, ":audit");
    let text = runtime.screen_text().unwrap();
    assert!(
        text.contains("> (palette)        Verify the audit log"),
        "{text}"
    );
    snapshot(&mut runtime, "admin_audit");
}

#[test]
fn esc_closes_the_palette_without_running_anything() {
    let tokio = tokio();
    let mut runtime = start(&tokio, &[]);
    type_text(&mut runtime, ":quit");
    runtime.press(Key::Esc).unwrap();
    let state = runtime.state();
    assert_eq!((state.modal, state.quit), (None, false));
}
