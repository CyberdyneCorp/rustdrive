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

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::Parser;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_cli::{ClientCommand, ClientGlobals, Env, Exit, Io};
use rustdrive_client::Client;
use rustdrive_client::auth::{FileTokenStore, Session, TokenSet, TokenStore};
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
    pub env: Env,
    pub client: Client,
}

/// A server the suites run against, with its users.
pub struct Harness {
    pub server: String,
    /// The fakes behind the server; `None` for the served node.
    pub world: Option<FakeWorld>,
    pub owner: User,
    pub member: User,
    pub admin: User,
    _dir: TempDir,
}

const OWNER_TOKEN: &str = "owner-token";
const MEMBER_TOKEN: &str = "member-token";
const ADMIN_TOKEN: &str = "admin-token";

impl Harness {
    /// The `/v1` router over a fresh [`FakeWorld`], served in process.
    pub async fn fakes() -> Self {
        let world = FakeWorld::new();
        let auth = FakeAuthenticator::default();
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
        let server = serve(&world, auth).await;
        let dir = tempfile::tempdir().expect("a temporary directory");
        Self {
            owner: user(&dir, &server, "olivia", OWNER_TOKEN),
            member: user(&dir, &server, "mia", MEMBER_TOKEN),
            admin: user(&dir, &server, "root", ADMIN_TOKEN),
            world: Some(world),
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

/// A name no other test run uses, so suites can share a served organization.
pub fn unique(prefix: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}-{nanos}-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

/// `user` signed in to `server` with `token`: a session in its own token file.
fn user(dir: &TempDir, server: &str, subject: &str, token: &str) -> User {
    let home = dir.path().join(subject);
    let store = FileTokenStore::new(home.join("tokens.json"));
    store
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
        env: Env {
            tokens: Some(Arc::new(store)),
            state_dir: Some(home.join("state")),
        },
        client: Client::new(server).unwrap().with_token(token),
    }
}

/// Serves the api router over `world` on a loopback port; returns its base URL.
async fn serve(world: &FakeWorld, auth: FakeAuthenticator) -> String {
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        services: Arc::new(world.services.clone()),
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
