//! [`crate::remote::Remote`] over the REST API with `rustdrive_client::Client` (decisions
//! D-4c.7 C3 and K6), one file per part of the drive area: `auth.rs` (stored session, device
//! flow, `GET /v1/me`), `files.rs` (the remote and local panes), `transfers.rs` (resumable
//! uploads, ranged downloads, the saved queue), `content.rs` (preview), `sharing.rs` (share
//! modal), `search.rs`, `usage.rs` (storage usage) and `admin.rs` (audit verify); and `feed.rs`, the feed area. The functions
//! of `content.rs` to `admin.rs` take a client that already carries the session's token and
//! organization ([`HttpRemote::client`]). The admin and operator areas implement their traits
//! in `remote/admin/http.rs` and `remote/operator/http.rs`.
//!
//! The session is the one `rustdrive login` stores (4b's token store); access tokens are
//! refreshed and rotated there and never leave this module.
//!
//! The `DriveRemote` and `FeedRemote` impls live here and only forward: each part implements its
//! calls in its own file and adds one-line forwards in its own section of the impl below.

mod admin;
mod auth;
mod content;
mod feed;
mod files;
mod search;
mod sharing;
mod transfers;
pub(crate) mod usage;
mod watch;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use rustdrive_client::Client;
use rustdrive_client::auth::{TokenSource, TokenStore};
use rustdrive_client::resume::{ResumeCache, ResumeKey};
use uuid::Uuid;

use self::feed::Feed;
use super::{
    ActivityBatch, AnnotationRow, AuditReport, Caller, CreatedFileRequest, CreatedLink, DeviceCode,
    DriveRemote, FeedRemote, FileDetails, FileRequestRow, Grant, InsightsAnswer, LocalFolder,
    NewFileRequest, NewGrant, NewLink, RemoteEntry, RemoteError, RemoteFolder, RemoteResult,
    SearchPage, ShareLink, Step, StorageUsage, ThumbnailAnswer, Transfer, Upload,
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
    /// The directory of the activity feed's cursor file; `None`: the client's default
    /// (`$XDG_STATE_HOME/rustdrive`).
    pub state_dir: Option<PathBuf>,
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
            state_dir: None,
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
    /// The activity feed, with the access token its client carries. Held across a poll.
    feed: tokio::sync::Mutex<Option<(String, Feed)>>,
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
            feed: tokio::sync::Mutex::new(None),
        })
    }

    /// Whether a stored session was found (or a device flow has been approved since). Call it
    /// while no command runs, as `launch` does.
    pub fn signed_in(&self) -> bool {
        self.tokens.try_lock().is_ok_and(|tokens| tokens.is_some())
    }

    /// An API client with a fresh access token and the selected organization.
    pub(crate) async fn client(&self) -> RemoteResult<Client> {
        Ok(self.session_client().await?.0)
    }

    /// [`HttpRemote::client`], and the access token it carries.
    async fn session_client(&self) -> RemoteResult<(Client, String)> {
        let mut tokens = self.tokens.lock().await;
        let source = tokens.as_mut().ok_or(RemoteError::Unauthenticated)?;
        let client = source.client().await.map_err(auth::remote_error)?;
        let token = source.session().tokens.access_token.clone();
        let client = match &self.config.org {
            Some(org) => client.with_tenant(org.clone()),
            None => client,
        };
        Ok((client, token))
    }

    /// The next batch of the activity feed. The feed's follower keeps the client it started
    /// with, so a new access token (refreshed, or another sign-in) starts a new feed, for the
    /// caller's tenant, from the cursor file: the TUI commits a batch before asking for the
    /// next, so nothing is lost or repeated.
    async fn next_activity_batch(&self) -> RemoteResult<ActivityBatch> {
        let (client, token) = self.session_client().await?;
        let mut feed = self.feed.lock().await;
        let current = match feed.take() {
            Some((started_with, current)) if started_with == token => current,
            _ => self.new_feed(client).await?,
        };
        feed.insert((token, current)).1.next().await
    }

    async fn new_feed(&self, client: Client) -> RemoteResult<Feed> {
        let tenant = client.get_me().await?.tenant_id.to_string();
        Feed::for_tenant(client, &tenant, self.config.state_dir.as_deref()).ok_or_else(|| {
            RemoteError::Local {
                message: "no home directory for the activity feed's cursor".into(),
            }
        })
    }

    async fn commit_activity_batch(&self) -> RemoteResult<()> {
        match &*self.feed.lock().await {
            Some((_, feed)) => feed.commit().await,
            None => Ok(()),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[async_trait]
impl DriveRemote for HttpRemote {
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

    async fn start_login(&self, admin: bool) -> RemoteResult<DeviceCode> {
        self.begin_login(admin).await
    }

    async fn finish_login(&self) -> RemoteResult<()> {
        self.complete_login().await
    }

    async fn me(&self) -> RemoteResult<Caller> {
        auth::me(&self.client().await?).await
    }

    // Usage (`usage.rs`).

    async fn usage(&self) -> RemoteResult<StorageUsage> {
        usage::usage(&self.client().await?).await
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

    // Content (`content.rs`).

    async fn file_details(&self, file: Uuid) -> RemoteResult<FileDetails> {
        content::file_details(&self.client().await?, file).await
    }

    async fn read_text(&self, file: Uuid, limit: u64) -> RemoteResult<Option<String>> {
        content::read_text(&self.client().await?, file, limit).await
    }

    async fn read_bytes(&self, file: Uuid, limit: u64) -> RemoteResult<Vec<u8>> {
        content::read_bytes(&self.client().await?, file, limit).await
    }

    async fn thumbnail(&self, file: Uuid) -> RemoteResult<ThumbnailAnswer> {
        content::thumbnail(&self.client().await?, file).await
    }

    async fn insights(&self, file: Uuid) -> RemoteResult<InsightsAnswer> {
        content::insights(&self.client().await?, file).await
    }

    async fn annotations(&self, file: Uuid) -> RemoteResult<Vec<AnnotationRow>> {
        content::annotations(&self.client().await?, file).await
    }

    // Sharing (`sharing.rs`).

    async fn list_grants(&self, node: Uuid) -> RemoteResult<Vec<Grant>> {
        sharing::list_grants(&self.client().await?, node).await
    }

    async fn add_grant(&self, node: Uuid, grant: NewGrant) -> RemoteResult<Grant> {
        sharing::add_grant(&self.client().await?, node, grant).await
    }

    async fn remove_grant(&self, node: Uuid, grant: Uuid) -> RemoteResult<()> {
        sharing::remove_grant(&self.client().await?, node, grant).await
    }

    async fn list_links(&self, node: Uuid) -> RemoteResult<Vec<ShareLink>> {
        sharing::list_links(&self.client().await?, node).await
    }

    async fn create_link(&self, node: Uuid, link: NewLink) -> RemoteResult<CreatedLink> {
        sharing::create_link(&self.client().await?, node, link).await
    }

    async fn revoke_link(&self, link: Uuid) -> RemoteResult<()> {
        sharing::revoke_link(&self.client().await?, link).await
    }

    async fn list_file_requests(&self, folder: Uuid) -> RemoteResult<Vec<FileRequestRow>> {
        sharing::list_file_requests(&self.client().await?, folder).await
    }

    async fn create_file_request(
        &self,
        folder: Uuid,
        request: NewFileRequest,
    ) -> RemoteResult<CreatedFileRequest> {
        sharing::create_file_request(&self.client().await?, folder, request).await
    }

    async fn close_file_request(&self, request: Uuid) -> RemoteResult<()> {
        sharing::close_file_request(&self.client().await?, request).await
    }

    // Search and audit verify (`search.rs`, `admin.rs`).

    async fn search(&self, query: &str) -> RemoteResult<SearchPage> {
        search::search(&self.client().await?, query).await
    }

    async fn verify_audit(&self) -> RemoteResult<AuditReport> {
        admin::verify_audit(&self.client().await?).await
    }
}

/// The change feed (`feed.rs`).
#[async_trait]
impl FeedRemote for HttpRemote {
    async fn next_activity(&self) -> RemoteResult<ActivityBatch> {
        self.next_activity_batch().await
    }

    async fn commit_activity(&self) -> RemoteResult<()> {
        self.commit_activity_batch().await
    }
}

/// Serves the real `/v1` router over the application's fakes on a loopback port, for the area
/// modules' tests.
#[cfg(test)]
pub(crate) mod test_server {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
    use rustdrive_application::tenancy::TenantRouter;
    use rustdrive_client::Client;
    use rustdrive_http::{ApiState, AppState, router};

    pub const MEMBER: &str = "member-token";
    pub const BOB: &str = "bob-token";
    pub const ADMIN: &str = "admin-token";

    /// A world with alice and bob as members and root as an admin, served; returns it with the
    /// base URL.
    pub async fn serve() -> (FakeWorld, String) {
        let world = FakeWorld::new();
        let auth = FakeAuthenticator::default();
        auth.insert(MEMBER, world.ctx("alice"));
        auth.insert(BOB, world.ctx("bob"));
        auth.insert(ADMIN, world.admin_ctx("root"));
        let health = ApiState {
            probes: Vec::new(),
            draining: Arc::new(AtomicBool::new(false)),
            probe_timeout: Duration::from_secs(1),
        };
        let state = AppState {
            auth: Arc::new(auth),
            router: Arc::new(TenantRouter::single(world.services.clone())),
        };
        let app = router(health, state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (world, format!("http://{addr}"))
    }

    pub fn client(base: &str, token: &str) -> Client {
        Client::new(base).unwrap().with_token(token)
    }

    /// An [`HttpRemote`] signed in with `token` to a fresh [`serve`]d world; the directory
    /// holds its local state and must outlive it.
    pub async fn serve_as(token: &str) -> (super::HttpRemote, tempfile::TempDir) {
        let (_world, base) = serve().await;
        signed_in(base, token)
    }

    /// An [`HttpRemote`] signed in with `token` to the server at `base`; the directory holds
    /// its local state and must outlive it.
    pub fn signed_in(base: String, token: &str) -> (super::HttpRemote, tempfile::TempDir) {
        use rustdrive_client::auth::{FileTokenStore, Session, TokenSet, TokenStore};
        use rustdrive_client::resume::ResumeCache;

        use super::{HttpConfig, HttpRemote, QUEUE_FILE};
        let dir = tempfile::tempdir().unwrap();
        let store = FileTokenStore::new(dir.path().join("tokens.json"));
        store
            .save(&Session {
                server: base.clone(),
                issuer: base.clone(),
                client_id: "rustdrive-cli".into(),
                tokens: TokenSet {
                    access_token: token.into(),
                    refresh_token: None,
                    expires_at: None,
                    scope: None,
                },
            })
            .unwrap();
        let config = HttpConfig {
            server: base,
            org: None,
            store: Arc::new(store),
            resume: ResumeCache::new(dir.path().join("uploads.json")),
            queue_file: dir.path().join(QUEUE_FILE),
            start_dir: dir.path().to_owned(),
            state_dir: Some(dir.path().join("state")),
        };
        (HttpRemote::new(config).unwrap(), dir)
    }
}

#[cfg(test)]
mod tests {
    use axum::extract::{Path as UrlPath, State};
    use axum::http::{HeaderMap, StatusCode};
    use rustdrive_client::auth::{FileTokenStore, Session, TokenSet};

    use super::*;
    use crate::remote::Remote;

    /// What the server saw of each request: the path's ID, the bearer token and the tenant.
    type Seen = Arc<Mutex<Vec<(Uuid, Option<String>, Option<String>)>>>;

    fn header(headers: &HeaderMap, name: &str) -> Option<String> {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    }

    /// An [`HttpRemote`] for `base` with a stored session holding `token`, its local state in
    /// `dir`.
    fn signed_in(base: &str, token: &str, org: Option<&str>, dir: &Path) -> Arc<dyn Remote> {
        let store = FileTokenStore::new(dir.join("tokens.json"));
        store
            .save(&Session {
                server: base.to_owned(),
                issuer: base.to_owned(),
                client_id: "rustdrive-cli".into(),
                tokens: TokenSet {
                    access_token: token.into(),
                    refresh_token: None,
                    expires_at: None,
                    scope: None,
                },
            })
            .unwrap();
        let config = HttpConfig {
            server: base.to_owned(),
            org: org.map(str::to_owned),
            store: Arc::new(store),
            resume: ResumeCache::new(dir.join("uploads.json")),
            queue_file: dir.join(QUEUE_FILE),
            start_dir: dir.to_owned(),
            state_dir: Some(dir.join("state")),
        };
        Arc::new(HttpRemote::new(config).unwrap())
    }

    /// A content or sharing call made through the `Remote` trait reaches the server with the
    /// stored session's token and the selected organization.
    #[tokio::test]
    async fn sharing_calls_carry_the_session_and_the_organization() {
        let seen: Seen = Arc::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app =
            axum::Router::new()
                .route(
                    "/v1/links/{id}",
                    axum::routing::delete(
                        |State(seen): State<Seen>,
                         UrlPath(id): UrlPath<Uuid>,
                         headers: HeaderMap| async move {
                            let bearer = header(&headers, "authorization");
                            let tenant = header(&headers, "x-rustdrive-tenant");
                            lock(&seen).push((id, bearer, tenant));
                            StatusCode::NO_CONTENT
                        },
                    ),
                )
                .with_state(Arc::clone(&seen));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let dir = tempfile::tempdir().unwrap();
        let remote = signed_in(&base, "t", Some("acme"), dir.path());

        let link = Uuid::from_u128(5);
        remote.revoke_link(link).await.unwrap();
        assert_eq!(
            *lock(&seen),
            [(link, Some("Bearer t".into()), Some("acme".into()))]
        );
        // Forwarded to the server (whose bare 404 this is), not a local "not supported".
        let closed = remote.close_file_request(link).await;
        assert!(
            matches!(closed, Err(RemoteError::Rejected { status: 404, .. })),
            "{closed:?}"
        );
    }

    /// The activity feed through the `Remote` trait: the caller's tenant from `GET /v1/me`, the
    /// TUI's own cursor file in the state directory, moved only by a commit.
    #[tokio::test]
    async fn the_activity_feed_follows_the_callers_tenant_from_its_own_cursor() {
        use rustdrive_client::types::files::{CreateFileRequest, CreateKind};

        let (world, base) = test_server::serve().await;
        let (_, root) = world.personal_drive("alice").await;
        let alice = test_server::client(&base, test_server::MEMBER);
        let dir = tempfile::tempdir().unwrap();
        let tenant = alice.get_me().await.unwrap().tenant_id;
        let cursor = dir
            .path()
            .join("state")
            .join(format!("cursor-{tenant}-tui"));
        let start = alice.start_cursor().await.unwrap().cursor;
        std::fs::create_dir_all(cursor.parent().unwrap()).unwrap();
        std::fs::write(&cursor, &start).unwrap();
        let remote = signed_in(&base, test_server::MEMBER, None, dir.path());

        let request = CreateFileRequest {
            name: "one".into(),
            parent_id: root.id.as_uuid(),
            kind: CreateKind::Folder,
            shortcut_target_id: None,
            description: None,
        };
        alice.create_file(&request, None).await.unwrap();
        let batch = remote.next_activity().await.unwrap();
        let names: Vec<_> = batch.events.iter().filter_map(|e| e.name.clone()).collect();
        assert_eq!(names, ["one"]);
        assert_eq!(std::fs::read_to_string(&cursor).unwrap().trim(), start);
        remote.commit_activity().await.unwrap();
        assert_ne!(std::fs::read_to_string(&cursor).unwrap().trim(), start);
    }
}
