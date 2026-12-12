//! Replay tests of Admin → Hooks on the demo fake (K9, C.6): components with their recent runs
//! and the bindings, a test run on a JSON sample (checked before sending) and its result,
//! toggling a binding on and off and its fail-open switch (confirmed when turned on), and an
//! upload of a local `.wasm` component. Snapshots: `tests/snapshots/admin_hooks/`.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod replay_admin;

use rustdrive_tui::keys::Key;
use rustdrive_tui::remote::admin::fake::AdminCall;
use rustdrive_tui::remote::fake::Call;
use rustdrive_tui::screens::ScreenId;
use rustdrive_tui::screens::admin::Screen;

use self::replay_admin::{
    admin, clear, demo, field_error, open, snapshot, start, tokio, type_text, wait_for_text,
    wait_until,
};

const HOOKS: ScreenId = ScreenId::Admin(Screen::Hooks);

fn tests_sent(calls: &[Call]) -> usize {
    let test = |c: &&Call| matches!(c, Call::Admin(AdminCall::TestHook(_)));
    calls.iter().filter(test).count()
}

#[test]
fn a_test_run_on_a_json_sample() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = start(&fake, &tokio, admin(), (110, 32));
    open(&mut runtime, HOOKS);
    wait_for_text(&mut runtime, "contains a card number");
    snapshot(&mut runtime, "hooks", "list");
    runtime.press(Key::Char('t')).unwrap();
    // Break the JSON body: refused here.
    runtime.press(Key::Tab).unwrap();
    runtime.press(Key::Tab).unwrap();
    clear(&mut runtime);
    type_text(&mut runtime, "{\"reject\": ");
    runtime.press(Key::Enter).unwrap();
    let error = field_error(&runtime, 2).expect("an error");
    assert!(error.starts_with("Not valid JSON"), "{error}");
    assert_eq!(tests_sent(&fake.calls()), 0);
    type_text(&mut runtime, "true}");
    runtime.press(Key::Enter).unwrap();
    let text = wait_for_text(&mut runtime, "Test of pii-scanner");
    assert!(text.contains("rejected"), "{text}");
    assert!(text.contains("the sample asks to be rejected"), "{text}");
    assert!(text.contains("48210 fuel"), "{text}");
    snapshot(&mut runtime, "hooks", "test_result");
    assert_eq!(tests_sent(&fake.calls()), 1);
}

#[test]
fn bindings_toggle_on_off_and_fail_open() {
    let tokio = tokio();
    let fake = demo();
    let mut runtime = start(&fake, &tokio, admin(), (110, 32));
    open(&mut runtime, HOOKS);
    wait_for_text(&mut runtime, "contains a card number");
    runtime.press(Key::Tab).unwrap();
    let binding = runtime
        .state()
        .admin
        .hooks
        .bindings
        .selected()
        .unwrap()
        .binding
        .clone();
    assert!(binding.enabled && !binding.fail_open);
    runtime.press(Key::Char('e')).unwrap();
    wait_for_text(&mut runtime, "The binding is off.");
    let stored = |id| fake.bindings().into_iter().find(|b| b.id == id).unwrap();
    assert!(!stored(binding.id).enabled);
    // Fail-open on asks first.
    runtime.press(Key::Char('o')).unwrap();
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("accepts the write unchecked"), "{text}");
    snapshot(&mut runtime, "hooks", "fail_open_confirm");
    runtime.press(Key::Char('y')).unwrap();
    wait_for_text(&mut runtime, "The binding now fails open.");
    assert!(stored(binding.id).fail_open);
    snapshot(&mut runtime, "hooks", "toggled");
    // Off again at once.
    runtime.press(Key::Char('o')).unwrap();
    wait_for_text(&mut runtime, "The binding now fails closed.");
    assert!(!stored(binding.id).fail_open);
}

#[test]
fn upload_a_local_component() {
    let tokio = tokio();
    let fake = demo();
    let dir = std::env::temp_dir().join(format!("rustdrive-hook-upload-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("scanner.wasm");
    std::fs::write(&path, b"\0asm\x0d\0\x01\0component").unwrap();
    let mut runtime = start(&fake, &tokio, admin(), (110, 32));
    open(&mut runtime, HOOKS);
    wait_for_text(&mut runtime, "contains a card number");
    runtime.press(Key::Char('u')).unwrap();
    type_text(&mut runtime, "pii-scanner");
    runtime.press(Key::Tab).unwrap();
    type_text(&mut runtime, "scanner.txt");
    runtime.press(Key::Enter).unwrap();
    let error = field_error(&runtime, 1).expect("an error");
    assert_eq!(error, "The path of a local .wasm component.");
    clear(&mut runtime);
    type_text(&mut runtime, path.to_str().unwrap());
    runtime.press(Key::Enter).unwrap();
    wait_for_text(&mut runtime, "Uploaded pii-scanner v5; bind it to use it.");
    wait_until(&mut runtime, |s| s.modal.is_none());
    let top = runtime
        .state()
        .admin
        .hooks
        .components
        .selected()
        .unwrap()
        .clone();
    assert_eq!(
        (top.name.as_str(), top.version, top.state.as_str()),
        ("pii-scanner", 5, "staged")
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
