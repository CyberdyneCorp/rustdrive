//! The TUI against a served node (task 3.2's compose smoke test): signed in with a stored
//! session, it opens the personal drive, uploads a local file of several chunks, stops after the
//! first chunk and is closed, then a restarted TUI shows the upload as paused, resumes it from
//! the server's offset through the shared tus resume cache, and the file lands with the right
//! bytes.
//!
//! It runs when `RUSTDRIVE_TEST_SERVER` (the API base URL) and `RUSTDRIVE_TEST_TOKEN` (a member's
//! access token) are set, as in `.github/workflows/tui.yml`, and skips otherwise.
//!
//! The console test (tui-console K21) also needs `RUSTDRIVE_TEST_OPERATOR_TOKEN`: an admin of
//! the server's operator organization holding `drive.operator.read`, with the admin scope, whose
//! tenant has a dead job of kind `tui.smoke`. It opens Home, requeues that job from Admin →
//! Jobs, and reads Operator → Overview, Shards and Tenants.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustdrive_client::auth::{FileTokenStore, Session, TokenSet, TokenStore};
use rustdrive_client::resume::ResumeCache;
use rustdrive_client::types::admin::{JobState, ListJobsQuery};
use rustdrive_client::types::files::ListFilesQuery;
use rustdrive_client::{Client, DownloadOptions};
use rustdrive_tui::keys::Key;
use rustdrive_tui::remote::http::{HttpConfig, HttpRemote};
use rustdrive_tui::runtime::Runtime;
use rustdrive_tui::screens::queue::Status;
use rustdrive_tui::{StartAt, app};
use sha2::{Digest, Sha256};
use termite::{Session as Terminal, Size, Theme};

const SETTLE: Duration = Duration::from_secs(120);
/// The server's chunk multiple: the file spans three full chunks and a partial one.
const CHUNK: usize = 5 * 1024 * 1024;
const FILE_SIZE: usize = 3 * CHUNK + 123_457;

struct Env {
    server: String,
    token: String,
}

fn env() -> Option<Env> {
    let var = |name| std::env::var(name).ok().filter(|v: &String| !v.is_empty());
    let (Some(server), Some(token)) = (var("RUSTDRIVE_TEST_SERVER"), var("RUSTDRIVE_TEST_TOKEN"))
    else {
        eprintln!("skipped: RUSTDRIVE_TEST_SERVER and RUSTDRIVE_TEST_TOKEN are not set");
        return None;
    };
    Some(Env { server, token })
}

/// A store holding the session `rustdrive login` would have saved for `env`.
fn store(dir: &Path, env: &Env) -> Arc<dyn TokenStore> {
    let store = FileTokenStore::new(dir.join("tokens.json"));
    let session = Session {
        server: env.server.clone(),
        issuer: std::env::var("RUSTDRIVE_TEST_ISSUER")
            .unwrap_or_else(|_| "http://127.0.0.1".into()),
        client_id: "rustdrive-cli".into(),
        tokens: TokenSet {
            access_token: env.token.clone(),
            refresh_token: None,
            expires_at: None,
            scope: None,
        },
    };
    store.save(&session).unwrap();
    Arc::new(store)
}

fn config(dir: &Path, env: &Env, store: &Arc<dyn TokenStore>) -> HttpConfig {
    let cache = dir.join("cache");
    HttpConfig {
        server: env.server.clone(),
        org: None,
        store: Arc::clone(store),
        resume: ResumeCache::new(cache.join("uploads.json")),
        queue_file: cache.join("tui-queue.json"),
        start_dir: dir.join("local"),
        state_dir: Some(dir.join("state")),
    }
}

/// The kind of the dead job `tui.yml` seeds for the console test.
const SEEDED_KIND: &str = "tui.smoke";

/// Moves the headless clock on and applies finished commands until `done` holds: polled screens
/// never settle, and their polls only fall due as the session's clock moves.
fn step_until(runtime: &mut Runtime, what: &str, mut done: impl FnMut(&mut Runtime) -> bool) {
    let deadline = Instant::now() + SETTLE;
    while !done(runtime) {
        let text = runtime.screen_text().unwrap_or_default();
        assert!(Instant::now() < deadline, "{what} never happened:\n{text}");
        runtime.advance(Duration::from_millis(100)).unwrap();
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Whether the screen shows `needle`.
fn shows(runtime: &mut Runtime, needle: &str) -> bool {
    runtime
        .screen_text()
        .is_ok_and(|text| text.contains(needle))
}

/// A TUI started with a stored session, settled on its first screen.
fn start(config: HttpConfig, tokio: &tokio::runtime::Runtime) -> Runtime {
    let remote = HttpRemote::new(config).unwrap();
    assert!(remote.signed_in());
    let terminal = Terminal::headless(Size::new(120, 30), Theme::default()).unwrap();
    let (state, start) = app::signed_in(StartAt::Files);
    let mut runtime =
        Runtime::new(terminal, state, Arc::new(remote), tokio.handle().clone()).unwrap();
    for msg in start {
        runtime.dispatch(msg).unwrap();
    }
    runtime.settle(SETTLE).unwrap();
    assert_eq!(runtime.state().notice, None, "{runtime:?}");
    runtime
}

fn press(runtime: &mut Runtime, keys: &[Key]) {
    for key in keys {
        runtime.press(*key).unwrap();
    }
}

/// Deterministic, incompressible-looking bytes.
fn content() -> Vec<u8> {
    let mut state: u32 = 0x1234_5678;
    (0..FILE_SIZE)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state.to_le_bytes()[0]
        })
        .collect()
}

#[test]
fn upload_restart_and_resume_from_the_server_offset() {
    let Some(env) = env() else { return };
    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("local");
    std::fs::create_dir(&local).unwrap();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let name = format!("tui-smoke-{nanos}.bin");
    let bytes = content();
    std::fs::write(local.join(&name), &bytes).unwrap();
    let store = store(dir.path(), &env);
    let tokio = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    // First run: the drive opens, the upload starts and stops after its first chunk.
    let mut first = start(config(dir.path(), &env, &store), &tokio);
    let root = first
        .state()
        .browser
        .folder
        .clone()
        .expect("the personal drive");
    let text = first.screen_text().unwrap();
    assert!(text.contains(&format!("Remote: {}", root.name)), "{text}");
    press(
        &mut first,
        &[Key::Tab, Key::Char('c'), Key::Char('2'), Key::Char(']')],
    );
    let deadline = Instant::now() + SETTLE;
    while first
        .state()
        .queue
        .items
        .first()
        .is_none_or(|i| i.done == 0)
    {
        assert!(Instant::now() < deadline, "no chunk arrived: {first:?}");
        first.step(Duration::from_millis(10)).unwrap();
    }
    press(&mut first, &[Key::Char(' ')]);
    first.settle(SETTLE).unwrap();
    let item = first.state().queue.items[0].clone();
    assert_eq!(item.status, Status::Paused);
    assert!(item.done > 0 && item.done < FILE_SIZE as u64, "{item:?}");
    drop(first);

    // The server kept the bytes; the restarted TUI shows the upload paused.
    let client = Client::new(&env.server)
        .unwrap()
        .with_token(env.token.clone());
    let upload = item.upload.expect("an upload id");
    let offset = tokio.block_on(client.upload_offset(upload)).unwrap().offset;
    assert_eq!(offset, item.done);
    let mut second = start(config(dir.path(), &env, &store), &tokio);
    press(&mut second, &[Key::Char('2'), Key::Char(']')]);
    let paused = &second.state().queue.items;
    assert_eq!((paused.len(), &paused[0].status), (1, &Status::Paused));
    assert!(second.screen_text().unwrap().contains("paused"));

    // Resuming continues from the server's offset and the file lands in the remote pane.
    press(&mut second, &[Key::Char(' ')]);
    second.settle(SETTLE).unwrap();
    let done = &second.state().queue.items[0];
    assert_eq!(done.status, Status::Done, "{second:?}");
    assert_eq!(done.resumed_from, Some(offset));
    press(&mut second, &[Key::Char('2')]);
    second.settle(SETTLE).unwrap();
    let entry = second
        .state()
        .browser
        .entries
        .iter()
        .find(|e| e.name == name)
        .cloned()
        .expect("the upload is listed");
    assert_eq!(entry.size, FILE_SIZE as u64);
    let downloaded = tokio.block_on(async {
        let stream = client
            .download(entry.id, &DownloadOptions::default())
            .await
            .unwrap();
        stream.expect("content").bytes().await.unwrap()
    });
    assert_eq!(Sha256::digest(&downloaded), Sha256::digest(&bytes));
    assert!(saved_queue_is_empty(dir.path(), &env.server));
    cleanup(&tokio, &client, root.id, &name);
}

fn saved_queue_is_empty(dir: &Path, server: &str) -> bool {
    let path: PathBuf = dir.join("cache/tui-queue.json");
    let saved: serde_json::Value = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    saved["servers"][server.trim_end_matches('/')].is_null()
}

/// Deletes the uploaded file, so reruns against one server do not pile up.
fn cleanup(tokio: &tokio::runtime::Runtime, client: &Client, folder: uuid::Uuid, name: &str) {
    tokio.block_on(async {
        let query = ListFilesQuery {
            parent_id: Some(folder),
            ..ListFilesQuery::default()
        };
        let files = client.list_files(&query).await.unwrap().files;
        for file in files.into_iter().filter(|f| f.name == name) {
            client.delete_file(file.id).await.unwrap();
        }
    });
}

#[test]
fn the_console_shows_home_requeues_a_dead_job_and_reads_the_install() {
    let Some(mut env) = env() else { return };
    let Some(token) = std::env::var("RUSTDRIVE_TEST_OPERATOR_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
    else {
        eprintln!("skipped: RUSTDRIVE_TEST_OPERATOR_TOKEN is not set");
        return;
    };
    env.token = token;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("local")).unwrap();
    let store = store(dir.path(), &env);
    let tokio = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let remote = HttpRemote::new(config(dir.path(), &env, &store)).unwrap();
    let terminal = Terminal::headless(Size::new(160, 48), Theme::default()).unwrap();
    let (state, start) = app::signed_in(StartAt::Home);
    let mut runtime =
        Runtime::new(terminal, state, Arc::new(remote), tokio.handle().clone()).unwrap();
    for msg in start {
        runtime.dispatch(msg).unwrap();
    }

    // Home: GET /v1/me grants the install permission, and the Jobs tile counts the dead job.
    step_until(&mut runtime, "the install permission", |r| {
        r.state().caps.install.contains("drive.operator.read")
    });
    step_until(&mut runtime, "the Jobs tile", |r| shows(r, "dead job"));
    step_until(&mut runtime, "the Install tile", |r| {
        shows(r, "shards ready")
    });

    // Admin → Jobs, filtered to dead jobs: requeue the seeded job after confirming.
    press(&mut runtime, &[Key::Char('4')]);
    step_until(&mut runtime, "the seeded dead job", |r| {
        shows(r, SEEDED_KIND)
    });
    runtime
        .dispatch(rustdrive_tui::msg::Msg::Action(
            rustdrive_tui::keys::Action::Admin(rustdrive_tui::screens::admin::Action::ShowDeadJobs),
        ))
        .unwrap();
    step_until(&mut runtime, "the dead filter", |r| {
        let rows = r.state().admin.jobs.list.rows();
        !rows.is_empty() && rows.iter().all(|j| j.state.name() == "dead")
    });
    while runtime
        .state()
        .admin
        .jobs
        .list
        .selected()
        .is_some_and(|j| j.kind != SEEDED_KIND)
    {
        press(&mut runtime, &[Key::Char('j')]);
    }
    press(&mut runtime, &[Key::Char('R')]);
    step_until(&mut runtime, "the requeue confirmation", |r| {
        r.state().admin.shared.dialog.is_some()
    });
    press(&mut runtime, &[Key::Char('y')]);
    let client = Client::new(&env.server)
        .unwrap()
        .with_token(env.token.clone());
    let query = ListJobsQuery {
        state: Some(JobState::Dead),
        kind: Some(SEEDED_KIND.to_owned()),
        ..ListJobsQuery::default()
    };
    step_until(&mut runtime, "the requeue on the server", |_| {
        tokio
            .block_on(client.list_jobs(&query))
            .is_ok_and(|list| list.jobs.is_empty())
    });

    // Operator: the overview counts this node's queue; Shards and Tenants answer the catalog's
    // lists, empty on this unsharded node, without a shard failing or an error, and say why
    // they are empty.
    press(&mut runtime, &[Key::Char('5')]);
    step_until(&mut runtime, "the overview", |r| {
        let overview = &r.state().operator.overview.live;
        overview.error.is_none()
            && overview
                .data
                .as_ref()
                .is_some_and(|o| o.node.roles.iter().any(|role| role == "api"))
    });
    press(&mut runtime, &[Key::Char(']')]);
    step_until(&mut runtime, "the shard list", |r| {
        let shards = &r.state().operator.shards.live;
        shards.error.is_none()
            && shards.data.is_some()
            && shows(r, "Shards · as of")
            && shows(r, "No shards configured: this node runs unsharded")
    });
    press(&mut runtime, &[Key::Char(']')]);
    step_until(&mut runtime, "the tenant table", |r| {
        let tenants = &r.state().operator.tenants.list.live;
        tenants.error.is_none()
            && tenants.data.is_some()
            && shows(r, "No tenants placed: this node runs unsharded")
    });
}
