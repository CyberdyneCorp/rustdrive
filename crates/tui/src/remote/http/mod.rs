//! [`Remote`] over the REST API with `rustdrive_client::Client` (decision D-4c.7 C3), one file
//! per area: `auth.rs` (stored session, device flow, `GET /v1/me`), `files.rs` (the remote and
//! local panes) and `transfers.rs` (resumable uploads, ranged downloads, the saved queue).
//!
//! The session is the one `rustdrive login` stores (4b's token store); access tokens are
//! refreshed and rotated there and never leave this module.
//!
//! Rust allows one `impl Remote for HttpRemote`, so it lives here and only forwards: each area
//! implements its calls in its own file and adds one-line forwards in its own section of the
//! impl below (the sections are kept apart so streams adding areas never touch the same lines).

mod auth;
mod files;
mod transfers;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use rustdrive_client::Client;
use rustdrive_client::auth::{TokenSource, TokenStore};
use rustdrive_client::resume::{ResumeCache, ResumeKey};
use uuid::Uuid;

use super::{
    Caller, DeviceCode, LocalFolder, Remote, RemoteEntry, RemoteError, RemoteFolder, RemoteResult,
    Step, Transfer, Upload,
};

/// The saved transfer queue's file name, beside the resume cache.
const QUEUE_FILE: &str = "tui-queue.json";

/// Where an [`HttpRemote`] keeps its session and local state.
#[derive(Debug, Clone)]
pub struct HttpConfig {
    /// The server's base URL.
    pub server: String,
    /// The organization to act in (`X-Rustdrive-Tenant`), when the token names several.
    pub org: Option<String>,
    pub store: Arc<dyn TokenStore>,
    /// The tus resume cache shared with the CLI.
    pub resume: ResumeCache,
    /// The saved transfer queue.
    pub queue_file: PathBuf,
    /// The directory the local pane opens on.
    pub start_dir: PathBuf,
}

impl HttpConfig {
    /// The defaults `rustdrive login` and `rustdrive cp` use: the keychain (or token file) and
    /// the resume cache under the user's cache directory; the queue beside it; the local pane
    /// on the current directory.
    pub fn standard(server: &str, org: Option<String>) -> anyhow::Result<Self> {
        let store = rustdrive_client::auth::default_store()?;
        let resume = ResumeCache::default_location()
            .ok_or_else(|| anyhow::anyhow!("no home directory for the upload resume cache"))?;
        Ok(Self {
            server: server.to_owned(),
            org,
            store,
            queue_file: resume.path().with_file_name(QUEUE_FILE),
            resume,
            start_dir: std::env::current_dir()?,
        })
    }
}

#[derive(Debug)]
pub struct HttpRemote {
    http: reqwest::Client,
    config: HttpConfig,
    /// The session's tokens; `None` until signed in. Held across a refresh, hence async.
    tokens: tokio::sync::Mutex<Option<TokenSource>>,
    /// The device flow in progress, if any.
    login: auth::Login,
    /// The resume-cache key of each upload this run started or resumed.
    uploads: Mutex<HashMap<Uuid, ResumeKey>>,
    /// Held around each read-change-write of the saved queue, so concurrent saves never
    /// interleave.
    queue: Mutex<()>,
    /// Upload chunk size: the server's chunk multiple, asked once.
    chunk: tokio::sync::OnceCell<u64>,
}

impl HttpRemote {
    /// A remote for `config.server`, signed in when the store holds a session for it. An
    /// insecure server (plain HTTP off loopback) is refused, as at `rustdrive login`.
    pub fn new(config: HttpConfig) -> RemoteResult<Self> {
        let http = reqwest::Client::new();
        let tokens = auth::stored_session(&http, &config)?;
        Ok(Self {
            http,
            config,
            tokens: tokio::sync::Mutex::new(tokens),
            login: auth::Login::default(),
            uploads: Mutex::new(HashMap::new()),
            queue: Mutex::new(()),
            chunk: tokio::sync::OnceCell::new(),
        })
    }

    /// Whether a stored session was found (or a device flow has been approved since). Call it
    /// while no command runs, as `launch` does.
    pub fn signed_in(&self) -> bool {
        self.tokens.try_lock().is_ok_and(|tokens| tokens.is_some())
    }

    /// An API client with a fresh access token and the selected organization.
    async fn client(&self) -> RemoteResult<Client> {
        let mut tokens = self.tokens.lock().await;
        let source = tokens.as_mut().ok_or(RemoteError::Unauthenticated)?;
        let client = source.client().await.map_err(auth::remote_error)?;
        Ok(match &self.config.org {
            Some(org) => client.with_tenant(org.clone()),
            None => client,
        })
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[async_trait]
impl Remote for HttpRemote {
    // Files (`files.rs`).

    async fn personal_root(&self) -> RemoteResult<RemoteFolder> {
        files::personal_root(&self.client().await?).await
    }

    async fn list_folder(&self, folder: Uuid) -> RemoteResult<Vec<RemoteEntry>> {
        files::list_folder(&self.client().await?, folder).await
    }

    async fn list_local(&self, dir: Option<PathBuf>) -> RemoteResult<LocalFolder> {
        files::list_local(dir.unwrap_or_else(|| self.config.start_dir.clone()))
    }

    // Auth (`auth.rs`).

    async fn start_login(&self) -> RemoteResult<DeviceCode> {
        self.begin_login().await
    }

    async fn finish_login(&self) -> RemoteResult<()> {
        self.complete_login().await
    }

    async fn me(&self) -> RemoteResult<Caller> {
        auth::me(&self.client().await?).await
    }

    // Transfers (`transfers.rs`).

    async fn start_upload(&self, source: &Path, folder: Uuid, name: &str) -> RemoteResult<Upload> {
        self.begin_upload(source, folder, name).await
    }

    async fn upload_chunk(&self, source: &Path, upload: Uuid, offset: u64) -> RemoteResult<Step> {
        self.send_chunk(source, upload, offset).await
    }

    async fn cancel_upload(&self, transfer: &Transfer, upload: Option<Uuid>) -> RemoteResult<()> {
        self.drop_upload(transfer, upload).await
    }

    async fn start_download(&self, transfer: &Transfer) -> RemoteResult<u64> {
        transfers::start_download(transfer)
    }

    async fn download_chunk(&self, transfer: &Transfer, offset: u64) -> RemoteResult<Step> {
        transfers::fetch_chunk(&self.client().await?, transfer, offset).await
    }

    async fn cancel_download(&self, transfer: &Transfer) -> RemoteResult<()> {
        transfers::remove_partial(transfer)
    }

    async fn load_queue(&self) -> RemoteResult<Vec<Transfer>> {
        let _serialised = lock(&self.queue);
        Ok(transfers::load_queue(
            &self.config.queue_file,
            &self.config.server,
        ))
    }

    async fn save_queue(&self, transfers: Vec<Transfer>) -> RemoteResult<()> {
        let _serialised = lock(&self.queue);
        transfers::save_queue(&self.config.queue_file, &self.config.server, &transfers)
    }

    // Content (W2-CONTENT: `content.rs`, `sharing.rs`) forwards here.

    // Search, feed and admin (W2-PALETTE: `search.rs`, `feed.rs`, `admin.rs`) forward here.
}
