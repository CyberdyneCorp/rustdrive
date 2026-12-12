//! Replay tests of the two-pane browser (task 3.1): vim keys in the focused pane, `Tab` to the
//! other pane, and a remote listing that never shows what the caller cannot read.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rustdrive_tui::keys::Key;
use rustdrive_tui::remote::fake::{FakeRemote, LOCAL_HOME};
use rustdrive_tui::runtime::Runtime;
use rustdrive_tui::screens::browser::Pane;
use rustdrive_tui::{StartAt, app};
use termite::testing::Snapshots;
use termite::{Session, Size, Theme};

const SETTLE: Duration = Duration::from_secs(10);

fn snapshots() -> Snapshots {
    Snapshots::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/snapshots/browser"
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

/// A drive whose root lists two files, then a folder, then a file the caller cannot read.
fn drive() -> Arc<FakeRemote> {
    let fake = FakeRemote::with_root("My Drive");
    let root = fake.root_id();
    fake.add_file(root, "a.txt", 120);
    let shared = fake.add_file(root, "b.txt", 4_096);
    fake.share(shared);
    let docs = fake.add_folder(root, "docs");
    fake.add_file(docs, "spec.md", 9_000);
    fake.add_unreadable_file(root, "salaries.xlsx");
    let home = Path::new(LOCAL_HOME);
    let src = fake.add_local_dir(home, "src");
    fake.add_local_file(home, "notes.md", 1_200);
    fake.add_local_file(&src, "main.rs", 300);
    Arc::new(fake)
}

#[test]
fn both_panes_open_side_by_side() {
    let tokio = tokio();
    let fake = drive();
    let mut runtime = start(&fake, &tokio);
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("Local: /home/demo"), "{text}");
    assert!(text.contains("Remote: My Drive\n"), "{text}");
    assert!(
        text.contains("-  src/"),
        "the local cursor is dimmed: {text}"
    );
    assert!(text.contains(">  a.txt"), "{text}");
    assert!(text.contains(" * b.txt"), "the shared marker: {text}");
    snapshots().assert(&mut runtime.draw().unwrap(), "two_panes");
}

#[test]
fn j_twice_and_l_open_the_third_row_folder() {
    let tokio = tokio();
    let fake = drive();
    let mut runtime = start(&fake, &tokio);
    press(&mut runtime, &[Key::Char('j'), Key::Char('j')]);
    assert_eq!(runtime.state().browser.cursor, 2);
    press(&mut runtime, &[Key::Char('l')]);
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("Remote: My Drive / docs\n"), "{text}");
    assert!(text.contains(">  spec.md"), "{text}");
    snapshots().assert(&mut runtime.draw().unwrap(), "jj_l_opens_folder");
    press(&mut runtime, &[Key::Char('h'), Key::Char('G')]);
    let text = runtime.screen_text().unwrap();
    assert!(text.contains(">  docs/"), "G goes to the last row: {text}");
    press(&mut runtime, &[Key::Char('g'), Key::Char('g')]);
    assert_eq!(runtime.state().browser.cursor, 0);
}

#[test]
fn tab_moves_the_focus_and_the_keys_to_the_local_pane() {
    let tokio = tokio();
    let fake = drive();
    let mut runtime = start(&fake, &tokio);
    press(&mut runtime, &[Key::Tab, Key::Char('j')]);
    assert_eq!(runtime.state().browser.focus, Pane::Local);
    assert_eq!(runtime.state().browser.local.cursor, 1);
    assert_eq!(runtime.state().browser.cursor, 0);
    let text = runtime.screen_text().unwrap();
    assert!(text.contains(">  notes.md"), "{text}");
    assert!(text.contains("-  a.txt"), "{text}");
    snapshots().assert(&mut runtime.draw().unwrap(), "tab_focus_local");
    press(&mut runtime, &[Key::Char('k'), Key::Char('l')]);
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("Local: /home/demo/src"), "{text}");
    assert!(text.contains(">  main.rs"), "{text}");
}

#[test]
fn unreadable_nodes_are_not_listed() {
    let tokio = tokio();
    let fake = drive();
    let mut runtime = start(&fake, &tokio);
    let names: Vec<_> = runtime
        .state()
        .browser
        .entries
        .iter()
        .map(|e| e.name.clone())
        .collect();
    assert_eq!(names, ["a.txt", "b.txt", "docs"]);
    assert!(!runtime.screen_text().unwrap().contains("salaries"));
}
