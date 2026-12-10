//! The harness of the sharing, change-feed and audit end-to-end suites (decision C14): it runs
//! `rustdrive_cli::execute_in` in process, as a signed-in user whose session lives in a
//! temporary token file, against one of two servers:
//!
//! - **fakes**: the real `/v1` router over the application's fakes, served on a loopback port
//!   by the test itself. It always runs, and it offers fixtures a served node cannot: a
//!   tampered audit chain and a clock moved past the change feed's retention window.
//! - **served**: the node `cli.yml` starts like `scripts/smoke/run.sh` (test issuer,
//!   `api,worker`), from `RUSTDRIVE_TEST_SERVER`, `RUSTDRIVE_TEST_TOKEN` (a member) and
//!   `RUSTDRIVE_TEST_ADMIN_TOKEN` (an admin of the same organization). Without them the served
//!   variant of a test prints why and passes.
//!
//! Every scenario has three users: `owner`, who owns what the scenario creates, `member`, a
//! second user of the organization, and `admin`, who holds `drive.admin.audit`. On the served
//! node `owner` and `admin` are the admin token's user.
#![allow(
    dead_code,
    reason = "each suite that includes this module uses part of it"
)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use axum::Json;
use axum::extract::State;
use axum::routing::{get, post};
use clap::Parser;
use rustdrive_application::auth::{AuthRequest, RequestAuthenticator};
use rustdrive_application::fakes::FakeWorld;
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::{AppError, ErrorCode, RequestContext};
use rustdrive_cli::{ClientCommand, ClientGlobals, Environment, Exit, Io};
use rustdrive_client::Client;
use rustdrive_client::auth::{Session, TokenSet};
use rustdrive_client::types::PageQuery;
use rustdrive_client::types::drives::{
    CreateDriveRequest, DriveKind, DriveRole, PutDriveMemberRequest,
};
use rustdrive_client::types::files::{CreateFileRequest, CreateKind};
use rustdrive_http::{ApiState, AppState, router};
use tempfile::TempDir;
use uuid::Uuid;

/// A client command line, parsed like the `rustdrive` binary parses it.
#[derive(Debug, Parser)]
struct Cli {
    #[command(flatten)]
    globals: ClientGlobals,
    #[command(subcommand)]
    command: ClientCommand,
}

/// What a command printed and how it ended.
#[derive(Debug)]
pub struct Outcome {
    pub exit: Exit,
    pub out: String,
    pub err: String,
}

impl Outcome {
    /// stdout as JSON (for `--json` runs).
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.out)
            .unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {}", self.out))
    }

    /// stderr as JSON (for failed `--json` runs).
    pub fn json_error(&self) -> serde_json::Value {
        serde_json::from_str(&self.err)
            .unwrap_or_else(|e| panic!("stderr is not JSON ({e}): {}", self.err))
    }

    /// Asserts how the command ended.
    #[track_caller]
    pub fn expect(self, exit: Exit) -> Self {
        assert_eq!(self.exit, exit, "{self:?}");
        self
    }

    /// Asserts that stdout contains `text`.
    #[track_caller]
    pub fn out_has(self, text: &str) -> Self {
        assert!(self.out.contains(text), "stdout lacks {text:?}: {self:?}");
        self
    }

    /// Asserts that stderr contains `text`.
    #[track_caller]
    pub fn err_has(self, text: &str) -> Self {
        assert!(self.err.contains(text), "stderr lacks {text:?}: {self:?}");
        self
    }
}

/// A signed-in user: the CLI's session and state directory, and an API client for setting
/// scenarios up.
#[derive(Debug)]
pub struct User {
    pub subject: String,
    pub env: Environment,
    pub client: Client,
}

/// A server the suites run against, with its users.
pub struct Harness {
    pub server: String,
    /// The fakes behind the server; `None` for the served node.
    pub world: Option<FakeWorld>,
    /// The access tokens the fakes' server accepts; `None` for the served node.
    pub tokens: Option<Arc<Tokens>>,
    pub owner: User,
    pub member: User,
    pub admin: User,
    _dir: TempDir,
}

pub const OWNER_TOKEN: &str = "owner-token";
const MEMBER_TOKEN: &str = "member-token";
const ADMIN_TOKEN: &str = "admin-token";

impl Harness {
    /// The `/v1` router over a fresh [`FakeWorld`], served in process.
    pub async fn fakes() -> Self {
        let world = FakeWorld::new();
        let auth = Arc::new(Tokens::default());
        let users = [
            ("olivia", OWNER_TOKEN, world.ctx("olivia")),
            ("mia", MEMBER_TOKEN, world.ctx("mia")),
            ("root", ADMIN_TOKEN, world.admin_ctx("root")),
        ];
        for (subject, token, ctx) in users {
            world.join(subject).await;
            world.personal_drive(subject).await;
            auth.insert(token, ctx);
        }
        let server = serve(&world, auth.clone()).await;
        let dir = tempfile::tempdir().expect("a temporary directory");
        Self {
            owner: user(&dir, &server, "olivia", OWNER_TOKEN),
            member: user(&dir, &server, "mia", MEMBER_TOKEN),
            admin: user(&dir, &server, "root", ADMIN_TOKEN),
            world: Some(world),
            tokens: Some(auth),
            server,
            _dir: dir,
        }
    }

    /// The served node of `cli.yml`, or `None` (with a note on stderr) when its variables are
    /// unset.
    pub async fn served() -> Option<Self> {
        let vars = [
            "RUSTDRIVE_TEST_SERVER",
            "RUSTDRIVE_TEST_TOKEN",
            "RUSTDRIVE_TEST_ADMIN_TOKEN",
        ];
        let [server, member, admin] = vars.map(|v| std::env::var(v).ok());
        let (Some(server), Some(member), Some(admin)) = (server, member, admin) else {
            eprintln!(
                "skipped: set {} to run against a served node",
                vars.join(", ")
            );
            return None;
        };
        let server = server.trim_end_matches('/').to_owned();
        let dir = tempfile::tempdir().expect("a temporary directory");
        let mut users = Vec::new();
        for (label, token) in [("owner", &admin), ("member", &member), ("admin", &admin)] {
            let mut signed_in = user(&dir, &server, label, token.trim());
            signed_in.subject = signed_in.client.get_me().await.unwrap().subject;
            users.push(signed_in);
        }
        let [owner, member, admin] = <[User; 3]>::try_from(users).unwrap();
        Some(Self {
            server,
            world: None,
            tokens: None,
            owner,
            member,
            admin,
            _dir: dir,
        })
    }

    /// Runs `rustdrive --server <server> <args…>` as `user`, with `stdin` as its input.
    pub async fn run_with_input(&self, user: &User, args: &[&str], stdin: &str) -> Outcome {
        let cli = self.parse(args);
        let (mut out, mut err, mut input) = (Vec::new(), Vec::new(), stdin.as_bytes());
        let mut io = Io {
            out: &mut out,
            err: &mut err,
            input: &mut input,
            interactive: false,
        };
        let exit = rustdrive_cli::execute_in(cli.command, &cli.globals, &user.env, &mut io).await;
        outcome(exit, &out, &err)
    }

    pub async fn run(&self, user: &User, args: &[&str]) -> Outcome {
        self.run_with_input(user, args, "").await
    }

    /// Runs a command that does not end by itself (`changes --follow`) for `duration`, then
    /// stops it the way Ctrl-C does: the run is dropped wherever it waits. `None` for the exit
    /// when it was still running.
    pub async fn run_for(
        &self,
        user: &User,
        args: &[&str],
        duration: Duration,
    ) -> (Option<Exit>, String, String) {
        let cli = self.parse(args);
        let (mut out, mut err, mut input) = (Vec::new(), Vec::new(), std::io::empty());
        let mut io = Io {
            out: &mut out,
            err: &mut err,
            input: &mut input,
            interactive: false,
        };
        let run = rustdrive_cli::execute_in(cli.command, &cli.globals, &user.env, &mut io);
        let exit = tokio::time::timeout(duration, run).await.ok();
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        (exit, text(&out), text(&err))
    }

    fn parse(&self, args: &[&str]) -> Cli {
        let command_line = ["rustdrive", "--server", &self.server]
            .into_iter()
            .chain(args.iter().copied());
        Cli::try_parse_from(command_line).unwrap_or_else(|e| panic!("{args:?}: {e}"))
    }

    /// The options naming the organization for `share add --everyone`: the fakes' tokens are
    /// opaque, so `--org`; the served node's tokens carry the `org` claim.
    pub async fn org_args(&self) -> Vec<String> {
        match &self.world {
            Some(world) => {
                let state = world.uow.state().await;
                let org = state.tenants.tenants[&world.tenant()]
                    .org
                    .as_str()
                    .to_owned();
                vec!["--org".to_owned(), org]
            }
            None => Vec::new(),
        }
    }

    /// The root folder of `user`'s personal drive.
    pub async fn personal_root(&self, user: &User) -> Uuid {
        let drives = user
            .client
            .list_drives(&PageQuery::default())
            .await
            .unwrap();
        drives
            .drives
            .into_iter()
            .find(|d| d.kind == DriveKind::Personal && d.owner.as_deref() == Some(&user.subject))
            .expect("a personal drive")
            .root_id
    }

    /// A new folder called `name` in `parent`, created by `user`.
    pub async fn mkdir(&self, user: &User, parent: Uuid, name: &str) -> Uuid {
        let request = CreateFileRequest {
            name: name.to_owned(),
            parent_id: parent,
            kind: CreateKind::Folder,
            shortcut_target_id: None,
            description: None,
        };
        user.client.create_file(&request, None).await.unwrap().id
    }

    /// A shared drive called `name`, organized by `owner`, with `member` as a plain member
    /// (editor of its root, not a manager); returns its root folder.
    pub async fn team_drive(&self, name: &str) -> Uuid {
        let request = CreateDriveRequest {
            name: name.to_owned(),
        };
        let drive = self
            .owner
            .client
            .create_drive(&request, None)
            .await
            .unwrap();
        let member = PutDriveMemberRequest {
            role: DriveRole::Member,
        };
        self.owner
            .client
            .put_drive_member(drive.id, &self.member.subject, &member)
            .await
            .unwrap();
        drive.root_id
    }
}

/// The access tokens the fakes' server accepts, each mapped straight to a request context
/// (like `FakeAuthenticator`), and revocable, so a test can expire a token mid-run.
#[derive(Debug, Default)]
pub struct Tokens {
    contexts: Mutex<HashMap<String, RequestContext>>,
}

impl Tokens {
    fn contexts(&self) -> MutexGuard<'_, HashMap<String, RequestContext>> {
        self.contexts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn insert(&self, token: &str, ctx: RequestContext) {
        self.contexts().insert(token.to_owned(), ctx);
    }

    /// From now on the server answers 401 to `token`.
    pub fn revoke(&self, token: &str) {
        self.contexts().remove(token);
    }

    fn context_of(&self, token: &str) -> Option<RequestContext> {
        self.contexts().get(token).cloned()
    }
}

#[async_trait]
impl RequestAuthenticator for Tokens {
    async fn authenticate(&self, request: &AuthRequest) -> Result<RequestContext, AppError> {
        let token = request.bearer.as_deref().unwrap_or_default();
        let mut ctx = self
            .context_of(token)
            .ok_or_else(|| AppError::new(ErrorCode::Unauthenticated, "invalid token"))?;
        ctx.request_id.clone_from(&request.request_id);
        Ok(ctx)
    }
}

/// A test OpenID issuer for one user's CLI session: each refresh issues a new access token the
/// fakes' server accepts or, after [`Issuer::hand_back_the_same_token`], the current one again.
#[derive(Debug, Clone)]
pub struct Issuer {
    state: Arc<IssuerState>,
}

#[derive(Debug)]
struct IssuerState {
    url: String,
    tokens: Arc<Tokens>,
    ctx: RequestContext,
    subject: String,
    /// Every access token issued, the session's first one included.
    issued: Mutex<Vec<String>>,
    same_token: AtomicBool,
}

impl IssuerState {
    fn issued(&self) -> MutexGuard<'_, Vec<String>> {
        self.issued.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Issuer {
    /// The access token issued last.
    pub fn current(&self) -> String {
        self.state.issued().last().cloned().unwrap()
    }

    /// How many refreshes issued a new token.
    pub fn refreshes(&self) -> usize {
        self.state.issued().len() - 1
    }

    /// Waits (up to 10 s) until `n` refreshes have issued a new token.
    pub async fn wait_for_refreshes(&self, n: usize) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while self.refreshes() < n {
            assert!(tokio::time::Instant::now() < deadline, "no refresh {n}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    pub fn hand_back_the_same_token(&self) {
        self.state.same_token.store(true, Ordering::SeqCst);
    }
}

async fn openid_configuration(State(state): State<Arc<IssuerState>>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "issuer": state.url,
        "token_endpoint": format!("{}/token", state.url),
    }))
}

async fn token_endpoint(State(state): State<Arc<IssuerState>>) -> Json<serde_json::Value> {
    let mut issued = state.issued();
    if !state.same_token.load(Ordering::SeqCst) {
        let fresh = format!("{}-session-{}", state.subject, issued.len());
        state.tokens.insert(&fresh, state.ctx.clone());
        issued.push(fresh);
    }
    // Valid for an hour as far as the client can tell: a refresh after a 401 is forced.
    Json(serde_json::json!({
        "access_token": issued.last().unwrap(),
        "token_type": "Bearer",
        "expires_in": 3600,
    }))
}

impl Harness {
    /// Replaces `user`'s CLI session (not their set-up client, which keeps `setup_token`) with
    /// a refreshable one from a new [`Issuer`]. Fakes only.
    pub async fn refreshable_session(&self, user: &User, setup_token: &str) -> Issuer {
        let tokens = self.tokens.clone().expect("the fakes");
        let ctx = tokens.context_of(setup_token).expect("a known token");
        let first = format!("{}-session-0", user.subject);
        tokens.insert(&first, ctx.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(IssuerState {
            url: url.clone(),
            tokens,
            ctx,
            subject: user.subject.clone(),
            issued: Mutex::new(vec![first.clone()]),
            same_token: AtomicBool::new(false),
        });
        let app = axum::Router::new()
            .route(
                "/.well-known/openid-configuration",
                get(openid_configuration),
            )
            .route("/token", post(token_endpoint))
            .with_state(state.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let session = Session {
            server: self.server.clone(),
            issuer: url,
            client_id: "rustdrive-cli-test".to_owned(),
            tokens: TokenSet {
                access_token: first,
                refresh_token: Some("refresh".to_owned()),
                expires_at: None,
                scope: None,
            },
        };
        user.env.store().unwrap().save(&session).unwrap();
        Issuer { state }
    }
}

/// A name no other test run uses, so suites can share a served organization.
pub fn unique(prefix: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}-{nanos}-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

/// `user` signed in to `server` with `token`: a session in its own token file, and the rest of
/// the CLI's state (change-feed cursors included) beside it.
fn user(dir: &TempDir, server: &str, subject: &str, token: &str) -> User {
    let env = Environment::in_dir(&dir.path().join(subject));
    env.store()
        .unwrap()
        .save(&Session {
            server: server.to_owned(),
            issuer: "http://127.0.0.1:1/unused-issuer".to_owned(),
            client_id: "rustdrive-cli-test".to_owned(),
            tokens: TokenSet {
                access_token: token.to_owned(),
                refresh_token: None,
                expires_at: None,
                scope: None,
            },
        })
        .unwrap();
    User {
        subject: subject.to_owned(),
        env,
        client: Client::new(server).unwrap().with_token(token),
    }
}

/// Serves the api router over `world` on a loopback port; returns its base URL.
async fn serve(world: &FakeWorld, auth: Arc<Tokens>) -> String {
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth,
        router: Arc::new(TenantRouter::single(world.services.clone())),
    };
    let app = router(health, state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn outcome(exit: Exit, out: &[u8], err: &[u8]) -> Outcome {
    Outcome {
        exit,
        out: String::from_utf8_lossy(out).into_owned(),
        err: String::from_utf8_lossy(err).into_owned(),
    }
}

/// Declares `<name>_on_fakes` and `<name>_served` tests running `scenario(&Harness)`.
#[macro_export]
macro_rules! on_both {
    ($name:ident, $scenario:path) => {
        mod $name {
            use super::*;

            #[tokio::test]
            async fn on_fakes() {
                $scenario(&Harness::fakes().await).await;
            }

            #[tokio::test]
            async fn served() {
                if let Some(h) = Harness::served().await {
                    $scenario(&h).await;
                }
            }
        }
    };
}
