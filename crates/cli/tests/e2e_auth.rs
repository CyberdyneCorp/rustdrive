//! `login`, `whoami` and `logout` end to end (task 3.1): the device flow against a mock
//! authorization server that approves (or denies) on a script, then the API server of
//! [`Stack::start`] accepting the token it issued.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod cli_support;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use axum::extract::{Form, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use cli_support::{Cli, MEMBER, Stack};
use rustdrive_cli::Exit;
use serde_json::json;

const CLIENT_ID: &str = "rustdrive-cli";
const USER_CODE: &str = "WDJB-MJHT";
const REFRESH_TOKEN: &str = "refresh-1";

/// How the mock answers one device-token poll.
#[derive(Debug, Clone, Copy)]
enum Poll {
    Pending,
    Approve,
    Deny,
    Expire,
}

#[derive(Debug, Default)]
struct IssuerState {
    base: String,
    /// The access token an approval issues: one the API server accepts.
    access_token: String,
    polls: VecDeque<Poll>,
    revoked: Vec<String>,
}

#[derive(Debug, Clone, Default)]
struct Issuer(Arc<Mutex<IssuerState>>);

impl Issuer {
    async fn serve(access_token: &str, polls: &[Poll]) -> (Self, String) {
        let issuer = Self::default();
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(configuration))
            .route("/device", post(device))
            .route("/token", post(token))
            .route("/revoke", post(revoke))
            .with_state(issuer.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        {
            let mut state = issuer.0.lock().unwrap();
            state.base.clone_from(&base);
            access_token.clone_into(&mut state.access_token);
            state.polls = polls.iter().copied().collect();
        }
        (issuer, base)
    }

    fn revoked(&self) -> Vec<String> {
        self.0.lock().unwrap().revoked.clone()
    }
}

async fn configuration(State(issuer): State<Issuer>) -> Json<serde_json::Value> {
    let base = issuer.0.lock().unwrap().base.clone();
    Json(json!({
        "issuer": base,
        "token_endpoint": format!("{base}/token"),
        "device_authorization_endpoint": format!("{base}/device"),
        "revocation_endpoint": format!("{base}/revoke"),
    }))
}

async fn device(State(issuer): State<Issuer>) -> Json<serde_json::Value> {
    let base = issuer.0.lock().unwrap().base.clone();
    Json(json!({
        "device_code": "device-code-1",
        "user_code": USER_CODE,
        "verification_uri": format!("{base}/activate"),
        "expires_in": 600,
        "interval": 1,
    }))
}

async fn token(
    State(issuer): State<Issuer>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    assert_eq!(form.get("client_id").map(String::as_str), Some(CLIENT_ID));
    let mut state = issuer.0.lock().unwrap();
    let poll = state.polls.pop_front().expect("a scripted poll answer");
    let error = match poll {
        Poll::Approve => {
            return Json(json!({
                "access_token": state.access_token,
                "token_type": "Bearer",
                "expires_in": 3600,
                "refresh_token": REFRESH_TOKEN,
            }))
            .into_response();
        }
        Poll::Pending => "authorization_pending",
        Poll::Deny => "access_denied",
        Poll::Expire => "expired_token",
    };
    (StatusCode::BAD_REQUEST, Json(json!({ "error": error }))).into_response()
}

async fn revoke(
    State(issuer): State<Issuer>,
    Form(form): Form<HashMap<String, String>>,
) -> StatusCode {
    issuer.0.lock().unwrap().revoked.push(form["token"].clone());
    StatusCode::OK
}

fn login_args<'a>(server: &'a str, issuer: &'a str) -> [&'a str; 7] {
    [
        "login",
        "--server",
        server,
        "--issuer",
        issuer,
        "--client-id",
        CLIENT_ID,
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn login_by_scripted_approval_then_whoami_then_logout() {
    let stack = Stack::start().await;
    let (issuer, issuer_url) =
        Issuer::serve(stack.member_token(), &[Poll::Pending, Poll::Approve]).await;
    let cli = Cli::new();

    let login = cli.run(&login_args(stack.base(), &issuer_url)).await;
    login.assert_ok();
    assert!(login.err.contains(USER_CODE), "{}", login.err);
    assert!(
        login.err.contains(&format!("{issuer_url}/activate")),
        "{}",
        login.err
    );
    assert_eq!(login.out, format!("Signed in to {}.\n", stack.base()));

    // No `--server`: login remembered it.
    let whoami = cli.run(&["whoami"]).await;
    whoami.assert_ok();
    assert!(
        whoami.out.starts_with(&format!("user:         {MEMBER}\n")),
        "{}",
        whoami.out
    );
    let me = cli.run(&["whoami", "--json"]).await;
    let me = me.assert_ok().json();
    assert_eq!(me["subject"], MEMBER);
    let tenant = me["tenantId"].as_str().unwrap();
    assert!(
        whoami.out.contains(&format!("organization: {tenant}\n")),
        "{}",
        whoami.out
    );

    let logout = cli.run(&["logout"]).await;
    logout.assert_ok();
    assert_eq!(logout.out, format!("Signed out of {}.\n", stack.base()));
    assert_eq!(issuer.revoked(), [REFRESH_TOKEN]);
    let after = cli.run(&["ls"]).await;
    assert_eq!(after.exit, Exit::Unauthenticated, "{}", after.err);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_denied_or_expired_code_stores_nothing() {
    for (poll, says) in [(Poll::Deny, "denied"), (Poll::Expire, "expired")] {
        let (_issuer, issuer_url) = Issuer::serve("unused", &[poll]).await;
        let cli = Cli::new();
        let login = cli
            .run(&login_args("http://127.0.0.1:9", &issuer_url))
            .await;
        assert_eq!(login.exit, Exit::Failure, "{poll:?}: {}", login.err);
        assert!(login.err.contains(says), "{poll:?}: {}", login.err);
        assert_eq!(login.out, "");
        assert!(!cli.dir.path().join("tokens.json").exists(), "{poll:?}");
        // Nothing remembered either: the next command still needs a server.
        let whoami = cli.run(&["whoami"]).await;
        assert_eq!(whoami.exit, Exit::Unauthenticated, "{poll:?}");
    }
}

#[tokio::test]
async fn commands_without_a_session_exit_3_and_name_login() {
    let cli = Cli::new();
    let nowhere = cli.run(&["ls"]).await;
    assert_eq!(nowhere.exit, Exit::Unauthenticated);
    assert!(nowhere.err.contains("rustdrive login"), "{}", nowhere.err);

    let somewhere = cli
        .run(&["ls", "drive:/", "--server", "http://127.0.0.1:9"])
        .await;
    assert_eq!(somewhere.exit, Exit::Unauthenticated);
    assert_eq!(
        somewhere.err,
        "rustdrive: not signed in to http://127.0.0.1:9; run `rustdrive login`\n"
    );
    let json = cli
        .run(&["whoami", "--json", "--server", "http://127.0.0.1:9"])
        .await;
    let err: serde_json::Value = serde_json::from_str(&json.err).unwrap();
    assert_eq!(err["exitCode"], 3);
    assert_eq!(err["title"], "Not signed in");
}

#[tokio::test]
async fn login_needs_a_server() {
    let cli = Cli::new();
    let login = cli.run(&["login"]).await;
    assert_eq!(login.exit, Exit::Usage, "{}", login.err);
    assert!(login.err.contains("--server"), "{}", login.err);
}

/// Regression: a corrupt `cli.json` used to read as "which server?", hiding the real error.
#[tokio::test]
async fn login_without_a_server_reports_a_corrupt_settings_file() {
    let cli = Cli::new();
    let settings = cli.dir.path().join("cli.json");
    std::fs::write(&settings, b"{not json").unwrap();
    let login = cli.run(&["login"]).await;
    assert_eq!(login.exit, Exit::Failure, "{}", login.err);
    assert!(login.err.contains("cli.json"), "{}", login.err);
    assert!(!login.err.contains("which server"), "{}", login.err);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_login_revokes_the_session_it_replaces() {
    let stack = Stack::start().await;
    let (issuer, issuer_url) =
        Issuer::serve(stack.member_token(), &[Poll::Approve, Poll::Approve]).await;
    let cli = Cli::new();
    cli.run(&login_args(stack.base(), &issuer_url))
        .await
        .assert_ok();
    assert_eq!(issuer.revoked(), Vec::<String>::new());
    cli.run(&login_args(stack.base(), &issuer_url))
        .await
        .assert_ok();
    assert_eq!(issuer.revoked(), [REFRESH_TOKEN]);
    cli.run(&["whoami"]).await.assert_ok();
}

#[tokio::test]
async fn logout_without_a_session_says_so() {
    let cli = Cli::new();
    let logout = cli.run(&["logout", "--server", "http://127.0.0.1:9"]).await;
    logout.assert_ok();
    assert_eq!(logout.out, "Not signed in to http://127.0.0.1:9.\n");
}
