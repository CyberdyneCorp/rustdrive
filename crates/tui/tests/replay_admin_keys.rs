//! Replay tests of Admin → Keys on the demo fake (K9, K10, C.2): the status panel, a rotation
//! after confirmation, and the typed confirmations of a shred: a mismatch sends nothing, a
//! paste is refused, 60 s without input cancels, and the typed tenant ID is what is sent.
//! Snapshots: `tests/snapshots/admin_keys/`.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod replay_admin;

use rustdrive_tui::keys::{Action as RootAction, Key};
use rustdrive_tui::msg::Msg;
use rustdrive_tui::remote::admin::fake::AdminCall;
use rustdrive_tui::remote::admin::types::{RotationState, Shred};
use rustdrive_tui::remote::fake::Call;
use rustdrive_tui::screens::ScreenId;
use rustdrive_tui::screens::admin::kit::dialog::{IDLE_TICKS, Kind};
use rustdrive_tui::screens::admin::{Action, Screen};
use uuid::Uuid;

use self::replay_admin::{
    admin, demo, field, field_error, open, paste, snapshot, start, tokio, type_text, wait_for_text,
    wait_until,
};

const KEYS: ScreenId = ScreenId::Admin(Screen::Keys);
const FORM: ScreenId = ScreenId::Admin(Screen::Form);
const TENANT: &str = "7e0a0000-0000-4000-8000-0000000000aa";

fn shreds(calls: &[Call]) -> usize {
    let shred = |c: &&Call| matches!(c, Call::Admin(AdminCall::Shred(_)));
    calls.iter().filter(shred).count()
}

fn on_keys(
    size: (u16, u16),
) -> (
    std::sync::Arc<rustdrive_tui::remote::fake::FakeRemote>,
    rustdrive_tui::runtime::Runtime,
    tokio::runtime::Runtime,
) {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = start(&fake, &tokio, admin(), size);
    open(&mut runtime, KEYS);
    wait_for_text(&mut runtime, "xchacha20poly1305");
    (fake, runtime, tokio)
}

#[test]
fn the_status_panel_and_a_rotation() {
    let (fake, mut runtime, _tokio) = on_keys((90, 24));
    snapshot(&mut runtime, "keys", "status");
    runtime.press(Key::Char('o')).unwrap();
    assert_eq!(
        runtime.state().modal,
        Some(ScreenId::Admin(Screen::Confirm))
    );
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("version 3 → 4"), "{text}");
    runtime.press(Key::Char('y')).unwrap();
    wait_for_text(&mut runtime, "Rotation started.");
    assert!(fake.calls().contains(&Call::Admin(AdminCall::RotateKeys)));
    wait_until(&mut runtime, |s| {
        let rotation = s
            .admin
            .keys
            .status
            .as_ref()
            .and_then(|k| k.rotation.as_ref());
        rotation.is_some_and(|r| r.state == RotationState::Running && r.to_version == 4)
    });
    let text = wait_for_text(&mut runtime, "refreshes every 10 s");
    assert!(text.contains("running"), "{text}");
    snapshot(&mut runtime, "keys", "rotating");
}

#[test]
fn a_mistyped_tenant_id_sends_nothing_and_a_paste_is_refused() {
    let (fake, mut runtime, _tokio) = on_keys((90, 26));
    runtime.press(Key::Char('S')).unwrap();
    assert_eq!(runtime.state().modal, Some(FORM));
    paste(&mut runtime, TENANT);
    assert_eq!(
        field(&runtime, 0),
        "",
        "a paste never fills a typed confirmation"
    );
    type_text(&mut runtime, "7e0a0000-0000-4000-8000-0000000000ab");
    runtime.press(Key::Enter).unwrap();
    assert_eq!(runtime.state().modal, Some(FORM), "still open");
    let error = field_error(&runtime, 0).expect("an error");
    assert!(error.contains("does not match"), "{error}");
    snapshot(&mut runtime, "keys", "shred_mismatch");
    runtime.step(std::time::Duration::from_millis(50)).unwrap();
    assert_eq!(shreds(&fake.calls()), 0);
}

#[test]
fn sixty_seconds_without_input_cancel_the_shred() {
    let (fake, mut runtime, _tokio) = on_keys((90, 26));
    runtime.press(Key::Char('S')).unwrap();
    type_text(&mut runtime, "7e0a");
    let dialog = runtime.state().admin.shared.dialog.as_ref().unwrap();
    let Kind::Form(form) = &dialog.kind else {
        panic!("a form")
    };
    let generation = form.generation;
    let tick = |runtime: &mut rustdrive_tui::runtime::Runtime, generation: u64| {
        let action = RootAction::Admin(Action::Expire(generation));
        runtime.dispatch(Msg::Action(action)).unwrap();
    };
    // The ticks of another dialog's timer count for nothing.
    for _ in 0..IDLE_TICKS {
        tick(&mut runtime, generation + 1);
    }
    assert_eq!(runtime.state().modal, Some(FORM));
    // A key restarts the count: 55 s idle, a key, then 55 s more keep it open.
    for _ in 1..IDLE_TICKS {
        tick(&mut runtime, generation);
    }
    type_text(&mut runtime, "0");
    for _ in 1..IDLE_TICKS {
        tick(&mut runtime, generation);
    }
    assert_eq!(runtime.state().modal, Some(FORM));
    // 60 s without input close it.
    tick(&mut runtime, generation);
    assert_eq!(runtime.state().modal, None);
    let text = runtime.screen_text().unwrap();
    assert!(
        text.contains("Cancelled after 60 s without input; nothing was sent."),
        "{text}"
    );
    snapshot(&mut runtime, "keys", "shred_expired");
    assert_eq!(shreds(&fake.calls()), 0);
}

#[test]
fn the_typed_tenant_id_is_sent_as_the_confirmation() {
    let (fake, mut runtime, _tokio) = on_keys((90, 26));
    runtime.press(Key::Char('S')).unwrap();
    type_text(&mut runtime, TENANT);
    snapshot(&mut runtime, "keys", "shred_typed");
    runtime.press(Key::Enter).unwrap();
    wait_for_text(&mut runtime, "The tenant's key was shredded.");
    let confirm: Uuid = TENANT.parse().unwrap();
    assert_eq!(fake.shredded(), [Shred::Tenant { confirm }]);
}

#[test]
fn a_blob_shred_asks_for_the_version_twice() {
    let (fake, mut runtime, _tokio) = on_keys((90, 26));
    let version = "0b0b0000-0000-4000-8000-000000000001";
    runtime.press(Key::Char('B')).unwrap();
    type_text(&mut runtime, "not-an-id");
    runtime.press(Key::Enter).unwrap();
    let error = field_error(&runtime, 0).expect("an error");
    assert!(error.starts_with("Not an ID"), "{error}");
    for _ in 0.."not-an-id".len() {
        runtime.press(Key::Backspace).unwrap();
    }
    type_text(&mut runtime, version);
    runtime.press(Key::Enter).unwrap();
    // Now the typed confirmation of that version.
    assert_eq!(field(&runtime, 0), "");
    snapshot(&mut runtime, "keys", "blob_confirm");
    type_text(&mut runtime, version);
    runtime.press(Key::Enter).unwrap();
    wait_until(&mut runtime, |s| s.modal.is_none());
    let version: Uuid = version.parse().unwrap();
    assert_eq!(fake.shredded(), [Shred::Blob { version }]);
}
