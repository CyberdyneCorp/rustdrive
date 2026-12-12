//! The TUI against a served node (task 3.2's compose smoke test): signed in with a stored
//! session, it opens the personal drive, uploads a local file of several chunks, stops after the
//! first chunk and is closed, then a restarted TUI shows the upload as paused, resumes it from
//! the server's offset through the shared tus resume cache, and the file lands with the right
//! bytes.
//!
//! It runs when `RUSTDRIVE_TEST_SERVER` (the API base URL) and `RUSTDRIVE_TEST_TOKEN` (a member's
//! access token) are set, as in `.github/workflows/tui.yml`, and skips otherwise.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustdrive_client::auth::{FileTokenStore, Session, TokenSet, TokenStore};
use rustdrive_client::resume::ResumeCache;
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
