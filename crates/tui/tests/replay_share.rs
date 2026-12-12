//! Replay tests of the share modal (task 3.4): the link form shows the created link's URL with
//! a copy action, a denied share shows the server's error inline and adds nothing, and file
//! requests are created on folders.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::time::Duration;

use rustdrive_tui::keys::Key;
use rustdrive_tui::remote::fake::{Call, FAKE_ORIGIN, FakeRemote};
use rustdrive_tui::remote::{GrantRole, LinkRole, NewGrant, NewLink, RemoteError, SubjectKind};
use rustdrive_tui::runtime::Runtime;
use rustdrive_tui::screens::ScreenId;
use rustdrive_tui::state::Level;
use rustdrive_tui::{StartAt, app};
use termite::testing::Snapshots;
use termite::{Session, Size, Theme};
use uuid::Uuid;

const SETTLE: Duration = Duration::from_secs(10);

fn snapshots() -> Snapshots {
    Snapshots::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/snapshots/share"
    ))
}

fn tokio() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

fn start(fake: &Arc<FakeRemote>, tokio: &tokio::runtime::Runtime) -> Runtime {
    let session = Session::headless(Size::new(80, 24), Theme::default()).unwrap();
    let (state, start) = app::signed_in(StartAt::Files);
    let remote = Arc::clone(fake) as Arc<dyn rustdrive_tui::remote::Remote>;
    let mut runtime = Runtime::new(session, state, remote, tokio.handle().clone()).unwrap();
    for msg in start {
        runtime.dispatch(msg).unwrap();
    }
    runtime.settle(SETTLE).unwrap();
    runtime
}

fn press(runtime: &mut Runtime, keys: &[Key]) {
    for key in keys {
        runtime.press(*key).unwrap();
        runtime.settle(SETTLE).unwrap();
    }
}

fn type_text(runtime: &mut Runtime, text: &str) {
    let keys: Vec<_> = text.chars().map(Key::Char).collect();
    press(runtime, &keys);
}

struct Drive {
    fake: Arc<FakeRemote>,
    report: Uuid,
    inbox: Uuid,
}

/// A drive listing `report.pdf`, shared with alice, then the folder `inbox`.
fn drive() -> Drive {
    let fake = FakeRemote::with_root("My Drive");
    let root = fake.root_id();
    let report = fake.add_file(root, "report.pdf", 52_000);
    fake.grant(
        report,
        NewGrant {
            subject_kind: SubjectKind::User,
            subject: "alice".into(),
            role: GrantRole::Editor,
        },
    );
    let inbox = fake.add_folder(root, "inbox");
    Drive {
        fake: Arc::new(fake),
        report,
        inbox,
    }
}

#[test]
fn the_link_form_shows_the_url_with_a_copy_action() {
    let tokio = tokio();
    let drive = drive();
    let mut runtime = start(&drive.fake, &tokio);
    press(&mut runtime, &[Key::Char('s')]);
    assert_eq!(runtime.state().modal, Some(ScreenId::Share));
    // Space twice: "Create a share link"; Tab to "Expires in days" past the role (view).
    press(
        &mut runtime,
        &[Key::Char(' '), Key::Char(' '), Key::Tab, Key::Tab],
    );
    type_text(&mut runtime, "7");
    let text = runtime.screen_text().unwrap();
    assert!(
        text.contains("  Action           Create a share link"),
        "{text}"
    );
    assert!(text.contains("> Expires in days  7_"), "{text}");
    press(&mut runtime, &[Key::Enter]);
    assert_eq!(
        drive.fake.last_link(),
        Some(NewLink {
            role: LinkRole::View,
            expires_in_days: Some(7),
            password: None,
            max_downloads: None,
        })
    );
    let url = format!("{FAKE_ORIGIN}/s/link-");
    let text = runtime.screen_text().unwrap();
    assert!(text.contains(&format!("Link created: {url}")), "{text}");
    assert!(text.contains("Enter copies the URL"), "{text}");
    assert!(
        text.contains("view  expires 2026-01-08  0 downloads"),
        "{text}"
    );
    snapshots().assert(&mut runtime.draw().unwrap(), "link_created");
    press(&mut runtime, &[Key::Enter]);
    let copied = runtime
        .session_mut()
        .clipboard()
        .unwrap()
        .map(str::to_owned);
    assert!(copied.is_some_and(|c| c.starts_with(&url)));
    assert!(
        runtime
            .screen_text()
            .unwrap()
            .contains("Copied to the clipboard.")
    );
}

#[test]
fn a_denied_share_is_shown_inline_and_adds_nothing() {
    let tokio = tokio();
    let drive = drive();
    drive.fake.fail(
        Call::AddGrant(drive.report),
        RemoteError::Forbidden {
            message: "you cannot share this file".into(),
        },
    );
    let mut runtime = start(&drive.fake, &tokio);
    press(&mut runtime, &[Key::Char('s'), Key::Tab, Key::Tab]);
    type_text(&mut runtime, "bob");
    press(&mut runtime, &[Key::Enter]);
    let text = runtime.screen_text().unwrap();
    assert!(
        text.contains("Error: permission denied: you cannot share this file"),
        "{text}"
    );
    assert!(
        text.contains("> Subject          bob_"),
        "the form keeps it: {text}"
    );
    assert!(!text.contains("user bob"), "{text}");
    assert_eq!(drive.fake.grants_of(drive.report).len(), 1);
    let notice = runtime.state().notice.clone().expect("a notice");
    assert_eq!(notice.level, Level::Error);
    snapshots().assert(&mut runtime.draw().unwrap(), "denied");
}

#[test]
fn a_rejected_grant_shows_the_servers_message_inline_and_adds_nothing() {
    let tokio = tokio();
    let drive = drive();
    let mut runtime = start(&drive.fake, &tokio);
    // Subject type: Space twice to "org"; role: Space twice to "editor", which an org cannot
    // hold, so the fake answers 422 as the server does.
    press(
        &mut runtime,
        &[
            Key::Char('s'),
            Key::Tab,
            Key::Char(' '),
            Key::Char(' '),
            Key::Tab,
        ],
    );
    type_text(&mut runtime, "acme");
    press(
        &mut runtime,
        &[Key::Tab, Key::Char(' '), Key::Char(' '), Key::Enter],
    );
    let text = runtime.screen_text().unwrap();
    assert!(
        text.contains("Error: this role cannot be granted to that subject (HTTP 422)"),
        "{text}"
    );
    assert!(
        text.contains("  Subject          acme"),
        "the form keeps it: {text}"
    );
    assert!(!text.contains("org acme"), "{text}");
    assert_eq!(drive.fake.grants_of(drive.report).len(), 1);
}

#[test]
fn an_expiry_too_far_ahead_is_refused_by_the_form() {
    let tokio = tokio();
    let drive = drive();
    let mut runtime = start(&drive.fake, &tokio);
    press(
        &mut runtime,
        &[
            Key::Char('s'),
            Key::Char(' '),
            Key::Char(' '),
            Key::Tab,
            Key::Tab,
        ],
    );
    type_text(&mut runtime, "3000000");
    press(&mut runtime, &[Key::Enter]);
    let text = runtime.screen_text().unwrap();
    assert!(
        text.contains("Expires in days must be at most 36500."),
        "{text}"
    );
    assert_eq!(drive.fake.links_of(drive.report), []);
    assert!(
        !drive.fake.calls().contains(&Call::CreateLink(drive.report)),
        "nothing is sent"
    );
}

#[test]
fn an_allowed_share_lists_the_new_grant_and_it_can_be_removed() {
    let tokio = tokio();
    let drive = drive();
    let mut runtime = start(&drive.fake, &tokio);
    press(&mut runtime, &[Key::Char('s'), Key::Tab, Key::Tab]);
    type_text(&mut runtime, "bob");
    press(&mut runtime, &[Key::Enter]);
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("  user bob  viewer"), "{text}");
    assert!(!text.contains("Error"), "{text}");
    // Back to the action row and on to "Remove a grant"; its picker lists alice first, and
    // Space moves it to bob.
    press(&mut runtime, &[Key::BackTab, Key::BackTab, Key::Char(' ')]);
    press(&mut runtime, &[Key::Tab, Key::Char(' '), Key::Enter]);
    let grants = drive.fake.grants_of(drive.report);
    let subjects: Vec<_> = grants.iter().map(|g| g.subject.as_str()).collect();
    assert_eq!(subjects, ["alice"]);
}

#[test]
fn a_file_request_is_created_on_a_folder() {
    let tokio = tokio();
    let drive = drive();
    let mut runtime = start(&drive.fake, &tokio);
    press(&mut runtime, &[Key::Char('j'), Key::Char('s')]);
    for _ in 0..4 {
        press(&mut runtime, &[Key::Char(' ')]);
    }
    press(&mut runtime, &[Key::Tab]);
    type_text(&mut runtime, "Receipts");
    press(&mut runtime, &[Key::Enter]);
    let text = runtime.screen_text().unwrap();
    assert!(
        text.contains(&format!("File request created: {FAKE_ORIGIN}/r/request-")),
        "{text}"
    );
    assert!(text.contains("  Receipts  open  0 uploads"), "{text}");
    assert_eq!(drive.fake.requests_of(drive.inbox).len(), 1);
}

#[test]
fn an_unavailable_authorization_service_is_a_warning_not_a_denial() {
    let tokio = tokio();
    let drive = drive();
    drive.fake.fail(
        Call::AddGrant(drive.report),
        RemoteError::Unavailable { retry_after: None },
    );
    let mut runtime = start(&drive.fake, &tokio);
    press(&mut runtime, &[Key::Char('s'), Key::Tab, Key::Tab]);
    type_text(&mut runtime, "bob");
    press(&mut runtime, &[Key::Enter]);
    let notice = runtime.state().notice.clone().expect("a notice");
    assert_eq!(notice.level, Level::Warning);
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("service unavailable; try again"), "{text}");
    assert!(!text.contains("permission denied"), "{text}");
    // The form is kept, so the same share goes through once the service answers.
    drive.fake.recover(&Call::AddGrant(drive.report));
    press(&mut runtime, &[Key::Enter]);
    assert_eq!(drive.fake.grants_of(drive.report).len(), 2);
}
