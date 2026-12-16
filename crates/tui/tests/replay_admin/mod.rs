//! What the Admin replay tests share: a headless console on the demo fake, signed in with the
//! given capabilities, opened on a sub-tab of Admin, and snapshots.
//!
//! The capabilities are set on the state directly: until `GET /v1/me` reports roles and scopes
//! (B.3), signing in through the fake would fill only permissions.
//!
//! Set `RUSTDRIVE_TUI_SHOTS` to a directory to also write each snapshot there as SVG.

#![allow(dead_code, reason = "each test file uses a part of this")]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustdrive_tui::caps::Capabilities;
use rustdrive_tui::keys::Key;
use rustdrive_tui::nav::{Route, Section};
use rustdrive_tui::remote::Remote;
use rustdrive_tui::remote::fake::FakeRemote;
use rustdrive_tui::runtime::Runtime;
use rustdrive_tui::screens::ScreenId;
use rustdrive_tui::screens::admin::kit::dialog::Kind;
use rustdrive_tui::state::State;
use termite::testing::{Snapshots, UpdateMode};
use termite::{Session, Size, Theme};

pub const SETTLE: Duration = Duration::from_secs(10);

pub fn tokio() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap()
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|n| (*n).to_owned()).collect()
}

/// A tenant admin signed in with the admin scope: every admin screen.
pub fn admin() -> Capabilities {
    Capabilities {
        permissions: set(&[
            "drive.admin.jobs",
            "drive.admin.keys",
            "drive.admin.groups",
            "drive.admin.audit",
            "drive.webhooks.manage",
            "drive.admin.hooks",
            "drive.site.publish",
            "drive.admin.quotas",
        ]),
        roles: set(&["admin"]),
        scopes: set(&["rustdrive:read", "rustdrive:write", "rustdrive:admin"]),
        install: BTreeSet::new(),
    }
}

/// A member who manages webhooks but is not a tenant admin.
pub fn webhook_member() -> Capabilities {
    Capabilities {
        permissions: set(&["drive.webhooks.manage", "drive.site.publish"]),
        roles: set(&["member"]),
        scopes: set(&["rustdrive:read", "rustdrive:write"]),
        install: BTreeSet::new(),
    }
}

/// The demo fake, its admin data included.
pub fn demo() -> Arc<FakeRemote> {
    Arc::new(FakeRemote::demo())
}

/// A console of `columns`×`rows` signed in with `caps`, on Home.
pub fn start(
    fake: &Arc<FakeRemote>,
    tokio: &tokio::runtime::Runtime,
    caps: Capabilities,
    size: (u16, u16),
) -> Runtime {
    let session = Session::headless(Size::new(size.0, size.1), Theme::default()).unwrap();
    let mut state = State::at(Route::new(Section::Home));
    state.caps = caps;
    let remote = Arc::clone(fake) as Arc<dyn Remote>;
    Runtime::new(session, state, remote, tokio.handle().clone()).unwrap()
}

/// Opens `screen` through the palette (`:<title>` Enter), as a person would.
pub fn open(runtime: &mut Runtime, screen: ScreenId) {
    runtime.press(Key::Char('4')).unwrap();
    while runtime.state().page() != screen {
        let before = runtime.state().page();
        runtime.press(Key::Char(']')).unwrap();
        assert_ne!(
            runtime.state().page(),
            before,
            "{screen:?} is not reachable"
        );
        assert_ne!(
            runtime.state().page(),
            ScreenId::Home,
            "{screen:?} is not reachable"
        );
    }
}

pub fn type_text(runtime: &mut Runtime, text: &str) {
    for c in text.chars() {
        runtime.press(Key::Char(c)).unwrap();
    }
}

/// Steps the runtime until `done` holds for its state.
pub fn wait_until(runtime: &mut Runtime, done: impl Fn(&State) -> bool) {
    let deadline = Instant::now() + SETTLE;
    while !done(runtime.state()) {
        assert!(
            Instant::now() < deadline,
            "timed out: {:?}",
            runtime.state().admin
        );
        runtime.step(Duration::from_millis(5)).unwrap();
    }
}

/// Steps until the screen's text contains `needle`.
pub fn wait_for_text(runtime: &mut Runtime, needle: &str) -> String {
    let deadline = Instant::now() + SETTLE;
    loop {
        runtime.step(Duration::from_millis(5)).unwrap();
        let text = runtime.screen_text().unwrap();
        if text.contains(needle) {
            return text;
        }
        assert!(
            Instant::now() < deadline,
            "`{needle}` never showed:\n{text}"
        );
    }
}

/// Pastes `text` (bracketed paste), as a terminal would.
pub fn paste(runtime: &mut Runtime, text: &str) {
    let input = termite::InteractionInput::Paste {
        text: text.to_owned(),
    };
    runtime.session_mut().inject_interaction(input).unwrap();
    runtime.step(Duration::ZERO).unwrap();
}

/// The value of the open form's field `index`.
pub fn field(runtime: &Runtime, index: usize) -> String {
    let dialog = runtime
        .state()
        .admin
        .shared
        .dialog
        .as_ref()
        .expect("a dialog");
    match &dialog.kind {
        Kind::Form(form) => form.fields[index].value.clone(),
        other => panic!("not a form: {other:?}"),
    }
}

/// The error under the open form's field `index`.
pub fn field_error(runtime: &Runtime, index: usize) -> Option<String> {
    let dialog = runtime
        .state()
        .admin
        .shared
        .dialog
        .as_ref()
        .expect("a dialog");
    match &dialog.kind {
        Kind::Form(form) => form.fields[index].error.clone(),
        other => panic!("not a form: {other:?}"),
    }
}

/// Erases the focused field of the open form.
pub fn clear(runtime: &mut Runtime) {
    for _ in 0..80 {
        runtime.press(Key::Backspace).unwrap();
    }
}

/// Compares the frame with `tests/snapshots/admin_<group>/<name>.snap`.
pub fn snapshot(runtime: &mut Runtime, group: &str, name: &str) {
    let dir = format!(
        "{}/tests/snapshots/admin_{group}",
        env!("CARGO_MANIFEST_DIR")
    );
    Snapshots::new(dir).assert(&mut runtime.draw().unwrap(), name);
    if let Ok(shots) = std::env::var("RUSTDRIVE_TUI_SHOTS") {
        let shots = Snapshots::new(shots).svg(true).update(UpdateMode::Always);
        shots.assert(&mut runtime.draw().unwrap(), &format!("{group}-{name}"));
    }
}
