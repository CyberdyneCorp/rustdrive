//! Replay tests of the transfer queue (task 3.2): three uploads queued from the local pane land
//! in the remote pane; a write into a read-only folder fails with the server's error and
//! uploads nothing; an upload cut off mid-way shows as paused after a restart and resumes from
//! the server's offset; and one frame with every state.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rustdrive_tui::keys::Key;
use rustdrive_tui::nav::Route;
use rustdrive_tui::remote::fake::{CHUNK, Call, FakeRemote, LOCAL_HOME};
use rustdrive_tui::remote::{Direction, RemoteError, Step, Transfer};
use rustdrive_tui::runtime::Runtime;
use rustdrive_tui::screens::ScreenId;
use rustdrive_tui::screens::queue::{self, Reply, Status};
use rustdrive_tui::{Msg, State};
use rustdrive_tui::{StartAt, app};
use termite::testing::Snapshots;
use termite::{Session, Size, Theme};
use uuid::Uuid;

const SETTLE: Duration = Duration::from_secs(10);

fn snapshots() -> Snapshots {
    Snapshots::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/snapshots/queue"
    ))
}

fn tokio() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

fn runtime(fake: &Arc<FakeRemote>, tokio: &tokio::runtime::Runtime, state: State) -> Runtime {
    let session = Session::headless(Size::new(120, 24), Theme::default()).unwrap();
    let remote = Arc::clone(fake) as Arc<dyn rustdrive_tui::remote::Remote>;
    Runtime::new(session, state, remote, tokio.handle().clone()).unwrap()
}

fn start(fake: &Arc<FakeRemote>, tokio: &tokio::runtime::Runtime) -> Runtime {
    let (state, start) = app::signed_in(StartAt::Files);
    let mut runtime = runtime(fake, tokio, state);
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

/// The demo drive with three local files to upload: `a.txt`, `b.bin` (three chunks), `c.md`.
fn drive() -> (Arc<FakeRemote>, PathBuf) {
    let fake = FakeRemote::with_root("My Drive");
    let home = Path::new(LOCAL_HOME);
    fake.add_local_file(home, "a.txt", 100);
    let big = fake.add_local_file(home, "b.bin", 2 * CHUNK + 10);
    fake.add_local_file(home, "c.md", 3_000);
    (Arc::new(fake), big)
}

fn statuses(runtime: &Runtime) -> Vec<Status> {
    let items = &runtime.state().queue.items;
    items.iter().map(|i| i.status.clone()).collect()
}

fn remote_names(runtime: &Runtime) -> Vec<String> {
    let entries = &runtime.state().browser.entries;
    entries.iter().map(|e| e.name.clone()).collect()
}

#[test]
fn three_uploads_finish_and_appear_in_the_remote_pane() {
    let tokio = tokio();
    let (fake, _) = drive();
    let mut runtime = start(&fake, &tokio);
    // Space marks each of the three local files; one `c` queues them all.
    let space = Key::Char(' ');
    press(&mut runtime, &[Key::Tab, space, space, space]);
    let text = runtime.screen_text().unwrap();
    assert!(
        text.contains(" + a.txt") && text.contains(">+ c.md"),
        "{text}"
    );
    press(&mut runtime, &[Key::Char('c')]);
    assert_eq!(
        runtime
            .state()
            .toasts
            .visible()
            .last()
            .map(|t| t.text.as_str()),
        Some("Queued 3 uploads.")
    );
    assert_eq!(
        statuses(&runtime),
        [Status::Done, Status::Done, Status::Done]
    );
    assert_eq!(remote_names(&runtime), ["a.txt", "b.bin", "c.md"]);
    assert_eq!(fake.saved(), [], "nothing left to resume");
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("Remote: My Drive\n"), "{text}");
    snapshots().assert(&mut runtime.draw().unwrap(), "uploads_landed");
    press(&mut runtime, &[Key::Char('2'), Key::Char(']')]);
    let text = runtime.screen_text().unwrap();
    assert!(text.contains("Transfers: 3 (0 running) | 100%"), "{text}");
    snapshots().assert(&mut runtime.draw().unwrap(), "uploads_done");
}

#[test]
fn a_write_into_a_read_only_folder_fails_and_uploads_nothing() {
    let tokio = tokio();
    let (fake, _) = drive();
    fake.make_read_only(fake.root_id());
    let mut runtime = start(&fake, &tokio);
    press(
        &mut runtime,
        &[Key::Tab, Key::Char('c'), Key::Char('2'), Key::Char(']')],
    );
    let statuses = statuses(&runtime);
    let [Status::Failed(RemoteError::Forbidden { message })] = statuses.as_slice() else {
        panic!("expected a denied write: {statuses:?}");
    };
    assert_eq!(message, "you can only read this folder");
    assert_eq!(runtime.state().queue.items[0].done, 0);
    assert!(remote_names(&runtime).is_empty(), "nothing was uploaded");
    let text = runtime.screen_text().unwrap();
    assert!(
        text.contains("failed: permission denied: you can only"),
        "{text}"
    );
    snapshots().assert(&mut runtime.draw().unwrap(), "write_denied");
}

#[test]
fn an_upload_cut_off_mid_way_is_paused_after_a_restart_and_resumes_from_the_server_offset() {
    let tokio = tokio();
    let (fake, big) = drive();
    let cut = Call::UploadChunk {
        source: big.clone(),
        offset: 2 * CHUNK,
    };
    fake.fail(
        cut.clone(),
        RemoteError::Unreachable {
            message: "connection reset".into(),
        },
    );
    let mut first = start(&fake, &tokio);
    press(&mut first, &[Key::Tab, Key::Char('j'), Key::Char('c')]);
    assert_eq!(first.state().queue.items[0].done, 2 * CHUNK);
    assert_eq!(fake.upload_offset(&big), Some(2 * CHUNK));
    drop(first);

    // The restarted TUI finds the saved transfer, paused, and resumes it on Space.
    fake.recover(&cut);
    let calls_before = fake.calls().len();
    let mut second = start(&fake, &tokio);
    press(&mut second, &[Key::Char('2'), Key::Char(']')]);
    assert_eq!(statuses(&second), [Status::Paused]);
    snapshots().assert(&mut second.draw().unwrap(), "paused_after_restart");
    press(&mut second, &[Key::Char(' ')]);
    assert_eq!(statuses(&second), [Status::Done]);
    assert_eq!(second.state().queue.items[0].resumed_from, Some(2 * CHUNK));
    let chunks: Vec<_> = fake.calls()[calls_before..]
        .iter()
        .filter_map(|call| match call {
            Call::UploadChunk { offset, .. } => Some(*offset),
            _ => None,
        })
        .collect();
    assert_eq!(chunks, [2 * CHUNK], "only the missing chunk is sent");
    let text = second.screen_text().unwrap();
    assert!(text.contains("(resumed at 32.0 KiB)"), "{text}");
    snapshots().assert(&mut second.draw().unwrap(), "resumed_done");
}

#[test]
fn cancelling_an_upload_paused_by_a_restart_discards_it_on_the_server() {
    let tokio = tokio();
    let (fake, big) = drive();
    let cut = Call::UploadChunk {
        source: big.clone(),
        offset: CHUNK,
    };
    fake.fail(
        cut.clone(),
        RemoteError::Unreachable {
            message: "reset".into(),
        },
    );
    let mut first = start(&fake, &tokio);
    press(&mut first, &[Key::Tab, Key::Char('j'), Key::Char('c')]);
    drop(first);
    fake.recover(&cut);
    assert_eq!(fake.upload_offset(&big), Some(CHUNK));
    assert!(fake.resumable(&big));

    // The restarted TUI knows no upload ID; `x` still discards the server's upload.
    let mut second = start(&fake, &tokio);
    press(
        &mut second,
        &[Key::Char('2'), Key::Char(']'), Key::Char('x')],
    );
    assert_eq!(statuses(&second), [Status::Cancelled]);
    assert_eq!(
        fake.upload_offset(&big),
        None,
        "the server's upload is gone"
    );
    assert!(!fake.resumable(&big), "and so is its resume entry");
    assert_eq!(fake.saved(), []);
}

#[test]
fn a_download_never_replaces_a_local_file() {
    let tokio = tokio();
    let (fake, _) = drive();
    fake.add_file(fake.root_id(), "a.txt", 10);
    let mut runtime = start(&fake, &tokio);
    press(&mut runtime, &[Key::Char('c')]);
    assert_eq!(runtime.state().queue.items, []);
    let toast = runtime
        .state()
        .toasts
        .visible()
        .last()
        .cloned()
        .expect("a toast");
    assert!(
        toast.text.contains("a.txt already exists"),
        "{}",
        toast.text
    );
    assert_eq!(
        fake.local_file(&Path::new(LOCAL_HOME).join("a.txt"))
            .map(|f| f.size),
        Some(100)
    );
}

#[test]
fn a_download_lands_in_the_local_pane() {
    let tokio = tokio();
    let (fake, _) = drive();
    fake.add_file(fake.root_id(), "report.pdf", CHUNK + 1);
    let mut runtime = start(&fake, &tokio);
    press(&mut runtime, &[Key::Char('c')]);
    let dest = Path::new(LOCAL_HOME).join("report.pdf");
    assert_eq!(fake.local_file(&dest).map(|f| f.size), Some(CHUNK + 1));
    let local = &runtime.state().browser.local.entries;
    assert!(local.iter().any(|e| e.name == "report.pdf"));
}

/// Every state in one frame, from `update` alone.
#[test]
fn every_state_has_its_row() {
    let tokio = tokio();
    let (fake, _) = drive();
    let mut state = State::at(Route::to(ScreenId::Queue).unwrap());
    let transfer = |name: &str, direction| Transfer {
        direction,
        name: name.into(),
        size: 10 * 1024,
        local: Path::new(LOCAL_HOME).join(name),
        remote: Uuid::from_u128(1),
        version: None,
    };
    let names = [
        "done.txt",
        "queued.bin",
        "paused.mp4",
        "denied.txt",
        "running.iso",
    ];
    for (index, name) in names.iter().enumerate() {
        let direction = if index == 2 {
            Direction::Download
        } else {
            Direction::Upload
        };
        apply(&mut state, queue::Msg::Add(transfer(name, direction)));
    }
    let started = |offset| Reply::Started {
        upload: Some(Uuid::from_u128(9)),
        offset,
    };
    let step = |offset, complete| Reply::Step(Step { offset, complete });
    reply(&mut state, 1, started(0));
    reply(&mut state, 1, step(10 * 1024, true));
    reply(&mut state, 2, started(0));
    reply(&mut state, 2, step(4 * 1024, false));
    // Pause queued.bin (paused.mp4 starts), pause paused.mp4 (denied.txt starts and fails,
    // running.iso starts), then resume queued.bin, which waits for running.iso.
    state.queue.cursor = 1;
    apply(
        &mut state,
        queue::Msg::Action(rustdrive_tui::keys::Action::PauseResume),
    );
    reply(
        &mut state,
        3,
        Reply::Started {
            upload: None,
            offset: 0,
        },
    );
    reply(&mut state, 3, step(2 * 1024, false));
    state.queue.cursor = 2;
    apply(
        &mut state,
        queue::Msg::Action(rustdrive_tui::keys::Action::PauseResume),
    );
    reply(
        &mut state,
        4,
        Reply::Failed(RemoteError::Forbidden {
            message: "you can only read this folder".into(),
        }),
    );
    state.queue.cursor = 1;
    apply(
        &mut state,
        queue::Msg::Action(rustdrive_tui::keys::Action::PauseResume),
    );
    reply(&mut state, 2, step(6 * 1024, false));
    state.notice = None;
    let expected = [
        Status::Done,
        Status::Queued,
        Status::Paused,
        Status::Failed(RemoteError::Forbidden {
            message: "you can only read this folder".into(),
        }),
        Status::Running,
    ];
    let actual: Vec<_> = state.queue.items.iter().map(|i| i.status.clone()).collect();
    assert_eq!(actual, expected);
    let mut runtime = runtime(&fake, &tokio, state);
    snapshots().assert(&mut runtime.draw().unwrap(), "every_state");
}

fn apply(state: &mut State, msg: queue::Msg) {
    rustdrive_tui::update(state, Msg::Queue(msg));
}

fn reply(state: &mut State, item: queue::ItemId, reply: Reply) {
    apply(state, queue::Msg::Reply { item, reply });
}
