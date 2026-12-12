//! Replay tests of search (`/`) on a headless Termite session and the fake remote: results
//! show only readable nodes, a query the server rejects shows its message inline, and an
//! unavailable server is a warning that keeps the previous results. Snapshots:
//! `tests/snapshots/search/`.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::time::Duration;

use rustdrive_tui::keys::Key;
use rustdrive_tui::remote::fake::{Call, FakeRemote};
use rustdrive_tui::remote::{Remote, RemoteError};
use rustdrive_tui::runtime::Runtime;
use rustdrive_tui::state::Level;
use rustdrive_tui::{StartAt, app};
use termite::testing::Snapshots;
use termite::{Session, Size, Theme};

const SETTLE: Duration = Duration::from_secs(10);
const QUERY: &str = r#"name ~ "md""#;

fn tokio() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap()
}

fn start(fake: &Arc<FakeRemote>, tokio: &tokio::runtime::Runtime) -> Runtime {
    let session = Session::headless(Size::new(80, 12), Theme::default()).unwrap();
    let (state, start) = app::signed_in(StartAt::Files);
    let remote = Arc::clone(fake) as Arc<dyn Remote>;
    let mut runtime = Runtime::new(session, state, remote, tokio.handle().clone()).unwrap();
    for msg in start {
        runtime.dispatch(msg).unwrap();
    }
    runtime.settle(SETTLE).unwrap();
    runtime
}

fn search(runtime: &mut Runtime, query: &str) {
    for c in query.chars() {
        runtime.press(Key::Char(c)).unwrap();
    }
    runtime.press(Key::Enter).unwrap();
    runtime.settle(SETTLE).unwrap();
}

fn snapshot(runtime: &mut Runtime, name: &str) {
    let snapshots = Snapshots::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/snapshots/search"
    ));
    snapshots.assert(&mut runtime.draw().unwrap(), name);
}

#[test]
fn results_list_only_readable_nodes() {
    let tokio = tokio();
    let fake = Arc::new(FakeRemote::demo());
    fake.add_unreadable_file(fake.root_id(), "salaries.md");
    let mut runtime = start(&fake, &tokio);
    runtime.press(Key::Char('/')).unwrap();
    search(&mut runtime, QUERY);
    assert!(fake.calls().contains(&Call::Search(QUERY.into())));
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("> README.md"), "{text}");
    assert!(text.contains("  plan.md"), "{text}");
    assert!(!text.contains("salaries"), "{text}");
    snapshot(&mut runtime, "results");

    runtime.press(Key::Down).unwrap();
    let state = runtime.state();
    assert_eq!(
        state.search.selected().map(|h| h.name.as_str()),
        Some("plan.md")
    );
}

#[test]
fn a_rejected_query_shows_the_servers_message_inline() {
    let tokio = tokio();
    let fake = Arc::new(FakeRemote::demo());
    let bad = "name ===";
    fake.fail(
        Call::Search(bad.into()),
        RemoteError::Rejected {
            status: 400,
            message: "expected a value".into(),
        },
    );
    let mut runtime = start(&fake, &tokio);
    runtime.press(Key::Char('/')).unwrap();
    search(&mut runtime, bad);
    let notice = runtime.state().notice.clone().expect("a notice");
    assert_eq!(notice.level, Level::Error);
    snapshot(&mut runtime, "rejected");
}

#[test]
fn an_unavailable_server_keeps_the_previous_results() {
    let tokio = tokio();
    let fake = Arc::new(FakeRemote::demo());
    let mut runtime = start(&fake, &tokio);
    runtime.press(Key::Char('/')).unwrap();
    search(&mut runtime, QUERY);
    fake.fail(
        Call::Search(QUERY.into()),
        RemoteError::Unavailable { retry_after: None },
    );
    runtime.press(Key::Enter).unwrap();
    runtime.settle(SETTLE).unwrap();
    let notice = runtime.state().notice.clone().expect("a notice");
    assert_eq!(notice.level, Level::Warning);
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("service unavailable; try again"), "{text}");
    assert!(text.contains("README.md"), "nothing is hidden: {text}");
}

#[test]
fn a_long_table_scrolls_to_keep_the_selection_in_view() {
    let tokio = tokio();
    let fake = Arc::new(FakeRemote::demo());
    for n in 1..=20 {
        fake.add_file(fake.root_id(), &format!("report-{n:02}.md"), 1);
    }
    let session = Session::headless(Size::new(80, 24), Theme::default()).unwrap();
    let (state, start) = app::signed_in(StartAt::Files);
    let remote = Arc::clone(&fake) as Arc<dyn Remote>;
    let mut runtime = Runtime::new(session, state, remote, tokio.handle().clone()).unwrap();
    for msg in start {
        runtime.dispatch(msg).unwrap();
    }
    runtime.settle(SETTLE).unwrap();
    runtime.press(Key::Char('/')).unwrap();
    search(&mut runtime, r#"name ~ "report""#);
    assert!(runtime.screen_text().unwrap().contains("> report-01.md"));

    runtime.press(Key::End).unwrap();
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("> report-20.md"), "{text}");
    assert!(text.contains("  report-09.md"), "{text}");
    assert!(!text.contains("report-08.md"), "{text}");
}
