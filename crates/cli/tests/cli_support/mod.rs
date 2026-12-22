//! Shared by the CLI's end-to-end tests (decision C14): commands parse from argv like the
//! binary's and run in process through `rustdrive_cli::execute_in`, with the token store,
//! settings and resume cache in a temporary directory.
//!
//! [`Stack::start`] is the server of `RUSTDRIVE_TEST_SERVER` (with `RUSTDRIVE_TEST_TOKEN` and
//! `RUSTDRIVE_TEST_ADMIN_TOKEN`, a member and an admin of one organization, as `cli.yml` serves
//! it), or without it the real `/v1` router served in process over the in-memory fakes, so the
//! suite always runs; `RUSTDRIVE_TEST_AUTHZ=rebac` runs those over `ReBAC`.
#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test support; not every test binary uses all of it"
)]

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::Router;
use axum::routing::MethodRouter;
use clap::Parser;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::usecases::ai::testing as ai;
use rustdrive_application::usecases::upload::testing::provision_keys;
use rustdrive_cli::{ClientCommand, ClientGlobals, Environment, Exit, Io, execute_in};
use rustdrive_client::Client;
use rustdrive_client::auth::{FileTokenStore, Session, TokenSet, TokenStore};
use rustdrive_client::types::PageQuery;
use rustdrive_client::types::drives::DriveKind;
use rustdrive_client::types::files::{CreateFileRequest, CreateKind, File};
use rustdrive_domain::NodeId;
use rustdrive_http::{ApiState, AppState, router};
use tempfile::TempDir;
use uuid::Uuid;

/// The subjects of the test tokens (the `test_issuer` example's, and the fakes').
pub const MEMBER: &str = "smoke-user";
pub const ADMIN: &str = "smoke-admin";
const FAKE_MEMBER_TOKEN: &str = "member-token";
/// Another token of the member, for what a refresh issues.
pub const FRESH_TOKEN: &str = "fresh-token";
const FAKE_ADMIN_TOKEN: &str = "admin-token";

#[derive(Debug, Parser)]
struct Argv {
    #[command(flatten)]
    globals: ClientGlobals,
    #[command(subcommand)]
    command: ClientCommand,
}

/// How a command run ended.
#[derive(Debug)]
pub struct Outcome {
    pub exit: Exit,
    pub out: String,
    pub err: String,
}

impl Outcome {
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.out).unwrap_or_else(|e| panic!("{e}: {}", self.out))
    }

    #[track_caller]
    pub fn assert_ok(&self) -> &Self {
        assert_eq!(
            self.exit,
            Exit::Success,
            "stdout: {}\nstderr: {}",
            self.out,
            self.err
        );
        self
    }
}

/// One user's CLI: its own token store, settings and resume cache.
pub struct Cli {
    pub dir: TempDir,
    pub env: Environment,
    /// Passed as `--server` unless the arguments name one.
    pub server: Option<String>,
}

impl Cli {
    /// Nobody signed in, no server remembered.
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let env = Environment::in_dir(dir.path());
        Self {
            dir,
            env,
            server: None,
        }
    }

    /// Signed in to `server` with `token` (no refresh token; it never expires here).
    pub fn signed_in(server: &str, token: &str) -> Self {
        let mut cli = Self::new();
        let store = FileTokenStore::new(cli.dir.path().join("tokens.json"));
        let session = Session {
            server: server.trim_end_matches('/').to_owned(),
            issuer: "http://127.0.0.1:9".into(),
            client_id: "rustdrive-cli".into(),
            tokens: TokenSet {
                access_token: token.into(),
                refresh_token: None,
                expires_at: None,
                scope: None,
            },
        };
        store.save(&session).unwrap();
        cli.server = Some(server.to_owned());
        cli
    }

    pub async fn run(&self, args: &[&str]) -> Outcome {
        self.run_with(args, "", false).await
    }

    /// Runs `rustdrive <args>` with `stdin`; `interactive` says whether a person could answer.
    pub async fn run_with(&self, args: &[&str], stdin: &str, interactive: bool) -> Outcome {
        let mut command_line = vec!["rustdrive"];
        if let Some(server) = &self.server
            && !args.contains(&"--server")
        {
            command_line.extend(["--server", server]);
        }
        command_line.extend(args);
        let parsed =
            Argv::try_parse_from(&command_line).unwrap_or_else(|e| panic!("{command_line:?}: {e}"));
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut input = stdin.as_bytes();
        let mut io = Io {
            out: &mut out,
            err: &mut err,
            input: &mut input,
            interactive,
        };
        let exit = execute_in(parsed.command, &parsed.globals, &self.env, &mut io).await;
        Outcome {
            exit,
            out: String::from_utf8(out).unwrap(),
            err: String::from_utf8(err).unwrap(),
        }
    }
}

/// The server the suite runs against.
pub enum Stack {
    Real {
        base: String,
        member_token: String,
        admin_token: String,
    },
    Fake {
        world: Box<FakeWorld>,
        base: String,
    },
}

impl Stack {
    /// The configured test server, else the in-process router over fakes.
    pub async fn start() -> Self {
        match std::env::var("RUSTDRIVE_TEST_SERVER") {
            Ok(base) if !base.is_empty() => Self::Real {
                base,
                member_token: env("RUSTDRIVE_TEST_TOKEN"),
                admin_token: env("RUSTDRIVE_TEST_ADMIN_TOKEN"),
            },
            _ => Self::fake().await,
        }
    }

    /// Always the in-process router over fakes, for what only the fakes can set up (such as a
    /// read-only drive grant, which the phase-1 rule of a real server cannot express).
    pub async fn fake() -> Self {
        Self::fake_with(FakeWorld::new(), |router| router).await
    }

    /// Like [`Stack::fake`], with AI insights turned on and consented to. Nothing makes them
    /// but [`Stack::make_insights`] or the test's own worker.
    pub async fn with_insights() -> Self {
        Self::insights_with(|router| router).await
    }

    /// Like [`Stack::with_insights`], but `insights` answers every request of
    /// `/v1/files/{id}/insights`, as a server that hides nothing from the client would.
    pub async fn answering(insights: MethodRouter) -> Self {
        Self::insights_with(|router| {
            Router::new()
                .route("/v1/files/{id}/insights", insights)
                .fallback_service(router)
        })
        .await
    }

    async fn insights_with(wrap: impl FnOnce(Router) -> Router) -> Self {
        let mut world = FakeWorld::new();
        ai::turn_on(&mut world.services.settings);
        let stack = Self::fake_with(world, wrap).await;
        if let Some(world) = stack.world() {
            ai::consent(&world.services, &world.admin_ctx(ADMIN)).await;
        }
        stack
    }

    /// Makes the insights of the member's file `id`; the model's summary is `summary`.
    pub async fn make_insights(&self, id: Uuid, summary: &str) {
        let world = self.world().expect("a fake stack");
        let ctx = world.ctx(MEMBER);
        ai::make_insights(&world.services, &ctx, NodeId::from_uuid(id), summary).await;
    }

    async fn fake_with(world: FakeWorld, wrap: impl FnOnce(Router) -> Router) -> Self {
        provision_keys(&world).await;
        for subject in [MEMBER, ADMIN] {
            world.join(subject).await;
            world.personal_drive(subject).await;
        }
        let auth = FakeAuthenticator::default();
        auth.insert(FAKE_MEMBER_TOKEN, world.ctx(MEMBER));
        auth.insert(FRESH_TOKEN, world.ctx(MEMBER));
        auth.insert(FAKE_ADMIN_TOKEN, world.admin_ctx(ADMIN));
        let base = serve(wrap(app(&world, auth))).await;
        Self::Fake {
            world: Box::new(world),
            base,
        }
    }

    pub fn base(&self) -> &str {
        match self {
            Self::Real { base, .. } | Self::Fake { base, .. } => base,
        }
    }

    pub fn member_token(&self) -> &str {
        match self {
            Self::Real { member_token, .. } => member_token,
            Self::Fake { .. } => FAKE_MEMBER_TOKEN,
        }
    }

    pub fn admin_token(&self) -> &str {
        match self {
            Self::Real { admin_token, .. } => admin_token,
            Self::Fake { .. } => FAKE_ADMIN_TOKEN,
        }
    }

    pub fn world(&self) -> Option<&FakeWorld> {
        match self {
            Self::Fake { world, .. } => Some(world),
            Self::Real { .. } => None,
        }
    }

    /// The member's CLI, signed in.
    pub fn member(&self) -> Cli {
        Cli::signed_in(self.base(), self.member_token())
    }

    pub fn member_client(&self) -> Client {
        Client::new(self.base())
            .unwrap()
            .with_token(self.member_token())
    }

    pub fn admin_client(&self) -> Client {
        Client::new(self.base())
            .unwrap()
            .with_token(self.admin_token())
    }
}

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("RUSTDRIVE_TEST_SERVER is set, {name} is not"))
}

fn app(world: &FakeWorld, auth: FakeAuthenticator) -> Router {
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(world.services.clone())),
    };
    router(health, state)
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// The root folder of the caller's personal drive.
pub async fn personal_root(client: &Client) -> Uuid {
    let drives = client.list_drives(&PageQuery::default()).await.unwrap();
    drives
        .drives
        .iter()
        .find(|d| d.kind == DriveKind::Personal)
        .expect("a personal drive")
        .root_id
}

pub async fn mkdir(client: &Client, parent_id: Uuid, name: &str) -> File {
    let request = CreateFileRequest {
        name: name.into(),
        parent_id,
        kind: CreateKind::Folder,
        shortcut_target_id: None,
        description: None,
    };
    client.create_file(&request, None).await.unwrap()
}

/// A fresh folder in the member's personal drive, so tests sharing a real server never meet;
/// returns its name (`drive:/<name>`).
pub async fn scratch(stack: &Stack) -> String {
    let client = stack.member_client();
    let root = personal_root(&client).await;
    let name = format!("cli-e2e-{}", Uuid::new_v4().simple());
    mkdir(&client, root, &name).await;
    name
}

/// A unique name for a shared drive.
pub fn unique(prefix: &str) -> String {
    format!("{prefix}-{}", &Uuid::new_v4().simple().to_string()[..12])
}
