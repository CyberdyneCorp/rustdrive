//! Quitting while a command waits on a tokio timer (the activity feed's retry, the HTTP feed's
//! quiet polls) exits cleanly: no worker panics when the tokio runtime shuts down after the
//! terminal is restored. Its own test binary, because it installs a process-wide panic hook.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rustdrive_tui::keys::Key;
use rustdrive_tui::msg::Msg;
use rustdrive_tui::remote::RemoteError;
use rustdrive_tui::remote::fake::FakeRemote;
use rustdrive_tui::runtime::Runtime;
use rustdrive_tui::screens::{ScreenId, activity};
use rustdrive_tui::{StartAt, app};
use termite::{Session, Size, Theme};

static PANICS: AtomicUsize = AtomicUsize::new(0);

#[test]
fn quitting_while_a_command_sleeps_on_a_tokio_timer_exits_cleanly() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        PANICS.fetch_add(1, Ordering::SeqCst);
        default_hook(info);
    }));
    let tokio = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let session = Session::headless(Size::new(80, 14), Theme::default()).unwrap();
    let (state, start) = app::signed_in(StartAt::Files);
    let remote = Arc::new(FakeRemote::demo());
    let mut runtime = Runtime::new(session, state, remote, tokio.handle().clone()).unwrap();
    for msg in start {
        runtime.dispatch(msg).unwrap();
    }
    runtime.settle(Duration::from_secs(10)).unwrap();

    // The feed polls for as long as the session lasts, so it never settles. A failed poll
    // schedules the next one after `activity::RETRY`, a tokio sleep.
    runtime.press(Key::Char('3')).unwrap();
    runtime
        .dispatch(Msg::Failed {
            screen: ScreenId::Activity,
            error: RemoteError::Unavailable { retry_after: None },
        })
        .unwrap();
    assert!(activity::RETRY > Duration::from_secs(1));
    std::thread::sleep(Duration::from_millis(100));

    runtime.press(Key::Char('q')).unwrap();
    runtime.run(Duration::ZERO).unwrap();
    drop(tokio);
    // Give the worker time to wake up on the runtime's shutdown.
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(PANICS.load(Ordering::SeqCst), 0, "a worker panicked");
}
