//! Replay tests of the sign-in (task 2.2): a start with a stored session opens the browser on
//! the personal drive; a start without one shows the device-flow code screen with the URL and
//! user code, then the drive once approved. No frame ever shows a token.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::time::{Duration, Instant};

use rustdrive_tui::StartAt;
use rustdrive_tui::app::{self, Start};
use rustdrive_tui::remote::RemoteError;
use rustdrive_tui::remote::fake::{Call, FAKE_TOKEN, FAKE_USER_CODE, FakeRemote};
use rustdrive_tui::runtime::Runtime;
use rustdrive_tui::screens::ScreenId;
use rustdrive_tui::screens::login::Phase;
use termite::testing::Snapshots;
use termite::{Session, Size, Theme};

const SETTLE: Duration = Duration::from_secs(10);

fn snapshots() -> Snapshots {
    Snapshots::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/snapshots/login"
    ))
}

fn tokio() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

fn launch(
    fake: &Arc<FakeRemote>,
    tokio: &tokio::runtime::Runtime,
    (state, start): Start,
) -> Runtime {
    let session = Session::headless(Size::new(80, 24), Theme::default()).unwrap();
    let remote = Arc::clone(fake) as Arc<dyn rustdrive_tui::remote::Remote>;
    let mut runtime = Runtime::new(session, state, remote, tokio.handle().clone()).unwrap();
    for msg in start {
        runtime.dispatch(msg).unwrap();
    }
    runtime
}

/// Steps the runtime until `done` holds.
fn step_until(runtime: &mut Runtime, done: impl Fn(&Runtime) -> bool) {
    let deadline = Instant::now() + SETTLE;
    while !done(runtime) {
        assert!(Instant::now() < deadline, "timed out: {runtime:?}");
        runtime.step(Duration::from_millis(5)).unwrap();
    }
}

/// The frame's text, checked for the session's token. A canary: the fake never hands
/// `FAKE_TOKEN` to the screens, so this only fails if a later change starts to. What keeps
/// tokens off screen is the types (`DeviceCode` and `Caller` have no credential field); the HTTP
/// remote's own tests (`remote/http/auth.rs`) check its device flow never lets one out.
fn screen(runtime: &mut Runtime) -> String {
    let text = runtime.screen_text().unwrap();
    assert!(!text.contains(FAKE_TOKEN), "a token is on screen:\n{text}");
    text
}

#[test]
fn a_stored_session_starts_on_the_personal_drive() {
    let tokio = tokio();
    let fake = Arc::new(FakeRemote::demo());
    let mut runtime = launch(&fake, &tokio, app::signed_in(StartAt::Files));
    runtime.settle(SETTLE).unwrap();
    assert_eq!(runtime.state().page(), ScreenId::Browser);
    let text = screen(&mut runtime);
    assert!(text.contains("Remote: My Drive\n"), "{text}");
    assert!(fake.calls().contains(&Call::Me));
    snapshots().assert(&mut runtime.draw().unwrap(), "logged_in_start");
}

#[test]
fn without_a_session_the_login_screen_shows_the_url_and_code_then_the_drive() {
    let tokio = tokio();
    let fake = Arc::new(FakeRemote::demo());
    fake.sign_out();
    fake.hold_login();
    let mut runtime = launch(&fake, &tokio, app::signed_out(StartAt::Files));
    step_until(&mut runtime, |r| {
        matches!(r.state().login.phase, Phase::Waiting(_))
    });
    let text = screen(&mut runtime);
    assert!(text.contains("Sign in to Rustdrive"), "{text}");
    assert!(
        text.lines()
            .any(|l| l.trim_matches([' ', '│']) == "https://id.example.test/device"),
        "{text}"
    );
    assert!(text.contains(&format!("  {FAKE_USER_CODE}")), "{text}");
    // The verification URL is a link (OSC 8 where the terminal has them, task B.8).
    let url = "https://id.example.test/device";
    let (row, line) = text
        .lines()
        .enumerate()
        .find(|(_, l)| l.trim_matches([' ', '│']) == url)
        .unwrap();
    let column = u16::try_from(line[..line.find(url).unwrap()].chars().count()).unwrap();
    let frame = runtime.draw().unwrap();
    let target = frame.text_target(column + 3, u16::try_from(row).unwrap());
    assert!(
        matches!(target, Some((_, termite::TextTarget::Link(href))) if href == url),
        "{target:?}"
    );
    snapshots().assert(&mut runtime.draw().unwrap(), "device_code");

    fake.approve_login();
    runtime.settle(SETTLE).unwrap();
    assert_eq!(runtime.state().page(), ScreenId::Browser);
    let text = screen(&mut runtime);
    assert!(text.contains("Remote: My Drive\n"), "{text}");
    snapshots().assert(&mut runtime.draw().unwrap(), "approved");
}

#[test]
fn a_denied_sign_in_stays_on_the_login_page_and_enter_tries_again() {
    let tokio = tokio();
    let fake = Arc::new(FakeRemote::demo());
    fake.sign_out();
    fake.fail(
        Call::FinishLogin,
        RemoteError::Forbidden {
            message: "the sign-in request was denied".into(),
        },
    );
    let mut runtime = launch(&fake, &tokio, app::signed_out(StartAt::Files));
    runtime.settle(SETTLE).unwrap();
    assert_eq!(runtime.state().page(), ScreenId::Login);
    let text = screen(&mut runtime);
    assert!(text.contains("Sign-in failed: permission denied"), "{text}");
    snapshots().assert(&mut runtime.draw().unwrap(), "denied");

    fake.recover(&Call::FinishLogin);
    runtime.press(rustdrive_tui::keys::Key::Enter).unwrap();
    runtime.settle(SETTLE).unwrap();
    assert_eq!(runtime.state().page(), ScreenId::Browser);
}

#[test]
fn an_expired_stored_session_falls_back_to_the_login_page() {
    let tokio = tokio();
    let fake = Arc::new(FakeRemote::demo());
    fake.sign_out();
    let mut runtime = launch(&fake, &tokio, app::signed_in(StartAt::Files));
    runtime.settle(SETTLE).unwrap();
    assert_eq!(runtime.state().page(), ScreenId::Login);
    let text = screen(&mut runtime);
    assert!(
        text.contains("Your session has ended; sign in again."),
        "{text}"
    );
    assert!(text.contains("Press Enter to sign in"), "{text}");
}
