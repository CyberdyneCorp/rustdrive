//! The `auth` module against a mock OIDC server served in process: discovery, the device grant
//! (approve, deny, expired code, slow down), refresh-token rotation (also across two processes
//! sharing one stored session), sign-out with revocation, and the token stores. Clocks are paused, so polling intervals are exact and instant.
//!
//! One test runs against a real Pyloros when `RUSTDRIVE_TEST_PYLOROS_ISSUER` and
//! `RUSTDRIVE_TEST_PYLOROS_CLI_CLIENT_ID` are set, and skips otherwise.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Form, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rustdrive_client::auth::{
    AuthError, DevicePoll, FileTokenStore, LoginOptions, OidcClient, Session, TokenSet,
    TokenSource, TokenStore, logout, start_login,
};
use serde_json::json;
use tokio::time::Instant;

const CLIENT_ID: &str = "rustdrive-cli";

/// How the mock answers one device-token poll.
#[derive(Debug, Clone, Copy)]
enum Answer {
    Pending,
    SlowDown,
    Denied,
    Expired,
    Approve,
}

#[derive(Debug, Default)]
struct MockState {
    base: String,
    /// `rustdrive_cli_client_id` of the protected-resource document.
    cli_client_id: Option<String>,
    /// `issuer` of the OpenID configuration; the base URL when `None`.
    claimed_issuer: Option<String>,
    /// `resource` of the protected-resource document; the base URL when `None`.
    claimed_resource: Option<String>,
    expires_in: u64,
    interval: Option<u64>,
    answers: VecDeque<Answer>,
    /// When each device-token poll arrived.
    polls: Vec<Instant>,
    /// The only refresh token the mock accepts; each refresh replaces it.
    live_refresh: Option<String>,
    issued: u32,
    refreshes: u32,
    revoked: Vec<String>,
    scopes_asked: Vec<String>,
}

#[derive(Debug, Clone, Default)]
struct Mock(Arc<Mutex<MockState>>);

impl Mock {
    async fn serve(self) -> String {
        let app = Router::new()
            .route(
                "/.well-known/oauth-protected-resource",
                get(protected_resource),
            )
            .route(
                "/.well-known/openid-configuration",
                get(openid_configuration),
            )
            .route("/device", post(device))
            .route("/token", post(token))
            .route("/revoke", post(revoke))
            .with_state(self.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        self.0.lock().unwrap().base.clone_from(&base);
        base
    }

    fn with(answers: &[Answer]) -> Self {
        let mock = Self::default();
        {
            let mut state = mock.0.lock().unwrap();
            state.cli_client_id = Some(CLIENT_ID.into());
            state.expires_in = 600;
            state.interval = Some(5);
            state.answers = answers.iter().copied().collect();
        }
        mock
    }

    fn state(&self) -> std::sync::MutexGuard<'_, MockState> {
        self.0.lock().unwrap()
    }
}

async fn protected_resource(State(mock): State<Mock>) -> Json<serde_json::Value> {
    let state = mock.state();
    Json(json!({
        "resource": state.claimed_resource.clone().unwrap_or_else(|| state.base.clone()),
        "authorization_servers": [state.base],
        "rustdrive_cli_client_id": state.cli_client_id,
    }))
}

async fn openid_configuration(State(mock): State<Mock>) -> Json<serde_json::Value> {
    let state = mock.state();
    let base = &state.base;
    Json(json!({
        "issuer": state.claimed_issuer.clone().unwrap_or_else(|| base.clone()),
        "token_endpoint": format!("{base}/token"),
        "device_authorization_endpoint": format!("{base}/device"),
        "revocation_endpoint": format!("{base}/revoke"),
    }))
}

async fn device(State(mock): State<Mock>, Form(form): Form<HashMap<String, String>>) -> Response {
    if form.get("client_id").map(String::as_str) != Some(CLIENT_ID) {
        return oauth_error("invalid_client");
    }
    let mut state = mock.state();
    state.scopes_asked.push(form["scope"].clone());
    Json(json!({
        "device_code": "device-code-1",
        "user_code": "WDJB-MJHT",
        "verification_uri": format!("{}/activate", state.base),
        "verification_uri_complete": format!("{}/activate?user_code=WDJB-MJHT", state.base),
        "expires_in": state.expires_in,
        "interval": state.interval,
    }))
    .into_response()
}

async fn token(State(mock): State<Mock>, Form(form): Form<HashMap<String, String>>) -> Response {
    if form.get("client_id").map(String::as_str) != Some(CLIENT_ID) {
        return oauth_error("invalid_client");
    }
    let mut state = mock.state();
    match form["grant_type"].as_str() {
        "urn:ietf:params:oauth:grant-type:device_code" => device_token(&mut state, &form),
        "refresh_token" => refresh_token(&mut state, &form),
        _ => oauth_error("unsupported_grant_type"),
    }
}

fn device_token(state: &mut MockState, form: &HashMap<String, String>) -> Response {
    assert_eq!(form["device_code"], "device-code-1");
    state.polls.push(Instant::now());
    match state.answers.pop_front().unwrap_or(Answer::Pending) {
        Answer::Pending => oauth_error("authorization_pending"),
        Answer::SlowDown => oauth_error("slow_down"),
        Answer::Denied => oauth_error("access_denied"),
        Answer::Expired => oauth_error("expired_token"),
        Answer::Approve => issue(state),
    }
}

fn refresh_token(state: &mut MockState, form: &HashMap<String, String>) -> Response {
    if state.live_refresh.as_deref() != Some(form["refresh_token"].as_str()) {
        return oauth_error("invalid_grant");
    }
    state.refreshes += 1;
    issue(state)
}

/// New tokens; the refresh token rotates.
fn issue(state: &mut MockState) -> Response {
    state.issued += 1;
    let refresh = format!("refresh-{}", state.issued);
    state.live_refresh = Some(refresh.clone());
    Json(json!({
        "access_token": format!("access-{}", state.issued),
        "token_type": "Bearer",
        "expires_in": 300,
        "refresh_token": refresh,
        "scope": "openid rustdrive:read",
    }))
    .into_response()
}

async fn revoke(State(mock): State<Mock>, Form(form): Form<HashMap<String, String>>) -> StatusCode {
    assert_eq!(form["token_type_hint"], "refresh_token");
    assert_eq!(form["client_id"], CLIENT_ID);
    mock.state().revoked.push(form["token"].clone());
    StatusCode::OK
}

fn oauth_error(error: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "error": error, "error_description": format!("mock says {error}") })),
    )
        .into_response()
}

/// An HTTP client without pooled connections: an idle pooled connection arms a 90 s timer, and
/// a paused clock would jump to it while a test waits for the mock to answer.
fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .pool_max_idle_per_host(0)
        .build()
        .unwrap()
}

fn options(server: &str) -> LoginOptions {
    LoginOptions {
        server: server.into(),
        ..LoginOptions::default()
    }
}

fn gaps(polls: &[Instant], start: Instant) -> Vec<u64> {
    let mut previous = start;
    polls
        .iter()
        .map(|&at| {
            let gap = at.duration_since(previous).as_secs();
            previous = at;
            gap
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn login_discovers_the_issuer_and_waits_for_approval() {
    let mock = Mock::with(&[Answer::Pending, Answer::SlowDown, Answer::Approve]);
    let server = mock.clone().serve().await;
    let http = http();

    let pending = start_login(&http, &options(&format!("{server}/")))
        .await
        .unwrap();
    let authorization = pending.authorization().clone();
    assert_eq!(authorization.user_code, "WDJB-MJHT");
    assert_eq!(authorization.verification_uri, format!("{server}/activate"));
    let started = Instant::now();
    let session = pending.finish().await.unwrap();

    assert_eq!(session.server, server, "the trailing slash is dropped");
    assert_eq!(session.issuer, server);
    assert_eq!(session.client_id, CLIENT_ID);
    assert_eq!(session.tokens.access_token, "access-1");
    assert_eq!(session.tokens.refresh_token.as_deref(), Some("refresh-1"));
    let state = mock.state();
    assert_eq!(
        gaps(&state.polls, started),
        [5, 5, 10],
        "polls at the server's interval, five seconds slower after slow_down"
    );
    assert!(state.scopes_asked[0].contains("rustdrive:share"));
    assert!(state.scopes_asked[0].contains("offline_access"));
}

#[tokio::test(start_paused = true)]
async fn a_denied_login_is_access_denied() {
    let mock = Mock::with(&[Answer::Pending, Answer::Denied]);
    let server = mock.clone().serve().await;
    let pending = start_login(&http(), &options(&server)).await.unwrap();
    assert!(matches!(
        pending.finish().await,
        Err(AuthError::AccessDenied)
    ));
}

#[tokio::test(start_paused = true)]
async fn an_expired_device_code_is_reported() {
    let mock = Mock::with(&[Answer::Expired]);
    let server = mock.clone().serve().await;
    let pending = start_login(&http(), &options(&server)).await.unwrap();
    assert!(matches!(
        pending.finish().await,
        Err(AuthError::ExpiredCode)
    ));
}

#[tokio::test(start_paused = true)]
async fn polling_stops_when_the_code_lifetime_runs_out() {
    let mock = Mock::with(&[]);
    mock.state().expires_in = 12;
    mock.state().interval = None;
    let server = mock.clone().serve().await;
    let pending = start_login(&http(), &options(&server)).await.unwrap();
    let started = Instant::now();
    assert!(matches!(
        pending.finish().await,
        Err(AuthError::ExpiredCode)
    ));
    assert_eq!(
        gaps(&mock.state().polls, started),
        [5, 5],
        "the default interval is 5 s, and no poll is sent after the code expired"
    );
}

#[tokio::test(start_paused = true)]
async fn a_zero_interval_still_waits_a_second_between_polls() {
    let mock = Mock::with(&[Answer::Pending, Answer::Pending, Answer::Approve]);
    mock.state().interval = Some(0);
    let server = mock.clone().serve().await;
    let pending = start_login(&http(), &options(&server)).await.unwrap();
    let started = Instant::now();
    pending.finish().await.unwrap();
    assert_eq!(gaps(&mock.state().polls, started), [1, 1, 1]);
}

#[tokio::test]
async fn one_poll_answers_pending_or_slow_down() {
    let mock = Mock::with(&[Answer::Pending, Answer::SlowDown, Answer::Approve]);
    let server = mock.clone().serve().await;
    let oidc = OidcClient::discover(http(), &server, CLIENT_ID)
        .await
        .unwrap();
    let authorization = oidc.start_device_authorization("openid").await.unwrap();
    assert_eq!(
        oidc.poll_device_token(&authorization).await.unwrap(),
        DevicePoll::Pending
    );
    assert_eq!(
        oidc.poll_device_token(&authorization).await.unwrap(),
        DevicePoll::SlowDown
    );
    assert!(matches!(
        oidc.poll_device_token(&authorization).await.unwrap(),
        DevicePoll::Approved(_)
    ));
}

#[tokio::test]
async fn explicit_issuer_and_client_skip_server_discovery() {
    let mock = Mock::with(&[]);
    mock.state().cli_client_id = None;
    let issuer = mock.clone().serve().await;
    let http = http();

    let missing = start_login(&http, &options(&issuer)).await.unwrap_err();
    assert!(matches!(missing, AuthError::Discovery(_)), "{missing}");

    // The server URL is not even contacted when both are given.
    let explicit = LoginOptions {
        server: "http://127.0.0.1:9".into(),
        issuer: Some(issuer.clone()),
        client_id: Some(CLIENT_ID.into()),
        scope: Some("openid rustdrive:read".into()),
    };
    start_login(&http, &explicit).await.unwrap();
    assert_eq!(mock.state().scopes_asked, ["openid rustdrive:read"]);
}

#[tokio::test]
async fn only_an_admin_login_asks_the_issuer_for_the_admin_scope() {
    let mock = Mock::with(&[]);
    let server = mock.clone().serve().await;
    let http = http();
    start_login(&http, &options(&server)).await.unwrap();
    let admin = LoginOptions {
        scope: LoginOptions::login_scope(true),
        ..options(&server)
    };
    start_login(&http, &admin).await.unwrap();
    let asked = mock.state().scopes_asked.clone();
    let has_admin = |scope: &str| scope.split(' ').any(|s| s == "rustdrive:admin");
    assert!(!has_admin(&asked[0]), "the default login: {}", asked[0]);
    assert!(has_admin(&asked[1]), "login --admin: {}", asked[1]);
    assert!(
        asked[1].contains("rustdrive:share"),
        "and the default scopes"
    );
}

#[tokio::test]
async fn an_issuer_claiming_another_name_is_refused() {
    let mock = Mock::with(&[]);
    mock.state().claimed_issuer = Some("https://evil.example".into());
    let server = mock.clone().serve().await;
    let error = start_login(&http(), &options(&server)).await.unwrap_err();
    assert!(matches!(error, AuthError::Discovery(_)), "{error}");
}

#[tokio::test]
async fn metadata_for_another_resource_is_refused() {
    let mock = Mock::with(&[]);
    mock.state().claimed_resource = Some("https://evil.example".into());
    let server = mock.clone().serve().await;
    let error = start_login(&http(), &options(&server)).await.unwrap_err();
    assert!(matches!(error, AuthError::Discovery(_)), "{error}");
    assert!(mock.state().scopes_asked.is_empty(), "no device code asked");
}

#[tokio::test]
async fn an_insecure_server_is_refused_before_any_request() {
    // Nothing is asked of the server: a non-loopback HTTP server could name any issuer, and
    // would receive the access token in the clear.
    for explicit in [false, true] {
        let login = LoginOptions {
            server: "http://drive.example".into(),
            issuer: explicit.then(|| "https://id.example".into()),
            client_id: explicit.then(|| CLIENT_ID.into()),
            scope: None,
        };
        let error = start_login(&http(), &login).await.unwrap_err();
        assert!(matches!(error, AuthError::Discovery(_)), "{error}");
    }
    let (_dir, store) = file_store();
    store
        .save(&session("http://drive.example", 0, "refresh-0"))
        .unwrap();
    let error = TokenSource::load(http(), store, "http://drive.example").unwrap_err();
    assert!(matches!(error, AuthError::Discovery(_)), "{error}");
}

fn session(server: &str, expires_at: u64, refresh: &str) -> Session {
    Session {
        server: server.into(),
        issuer: server.into(),
        client_id: CLIENT_ID.into(),
        tokens: TokenSet {
            access_token: "access-0".into(),
            refresh_token: Some(refresh.into()),
            expires_at: Some(expires_at),
            scope: Some("openid rustdrive:read".into()),
        },
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn file_store() -> (tempfile::TempDir, Arc<FileTokenStore>) {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(FileTokenStore::new(dir.path().join("tokens.json")));
    (dir, store)
}

#[tokio::test]
async fn a_fresh_token_is_used_without_refreshing() {
    let mock = Mock::with(&[]);
    let server = mock.clone().serve().await;
    let (_dir, store) = file_store();
    store
        .save(&session(&server, now_secs() + 3_600, "refresh-0"))
        .unwrap();

    let mut source = TokenSource::load(http(), store, &server).unwrap();
    assert_eq!(source.access_token().await.unwrap(), "access-0");
    assert_eq!(mock.state().refreshes, 0);
}

#[tokio::test]
async fn an_expiring_token_is_refreshed_and_the_rotation_saved() {
    let mock = Mock::with(&[]);
    let server = mock.clone().serve().await;
    mock.state().live_refresh = Some("refresh-0".into());
    let (_dir, store) = file_store();
    store
        .save(&session(&server, now_secs() + 30, "refresh-0"))
        .unwrap();

    let mut source = TokenSource::load(http(), store.clone(), &server).unwrap();
    assert_eq!(source.access_token().await.unwrap(), "access-1");
    assert_eq!(mock.state().refreshes, 1);
    let saved = store.load(&server).unwrap().unwrap();
    assert_eq!(saved.tokens.access_token, "access-1");
    assert_eq!(
        saved.tokens.refresh_token.as_deref(),
        Some("refresh-1"),
        "the rotated refresh token is stored at once"
    );

    // The spent refresh token no longer works: a store holding only it has expired.
    store.save(&session(&server, 0, "refresh-0")).unwrap();
    let mut stale = TokenSource::load(http(), store, &server).unwrap();
    assert!(matches!(
        stale.access_token().await,
        Err(AuthError::SessionExpired)
    ));
}

#[tokio::test]
async fn a_second_process_adopts_the_rotation_of_the_first() {
    let mock = Mock::with(&[]);
    let server = mock.clone().serve().await;
    mock.state().live_refresh = Some("refresh-0".into());
    let (_dir, store) = file_store();
    store
        .save(&session(&server, now_secs() + 30, "refresh-0"))
        .unwrap();

    // Both load the session before either refreshes, like a long-running TUI and a CLI run.
    let mut first = TokenSource::load(http(), store.clone(), &server).unwrap();
    let mut second = TokenSource::load(http(), store.clone(), &server).unwrap();
    first.refresh().await.unwrap();
    second.refresh().await.unwrap();

    assert_eq!(second.access_token().await.unwrap(), "access-1");
    assert_eq!(
        second.session().tokens.refresh_token.as_deref(),
        Some("refresh-1")
    );
    assert_eq!(
        mock.state().refreshes,
        1,
        "the spent refresh-0 is never presented again"
    );
}

#[tokio::test]
async fn a_rotation_stored_while_this_process_refreshed_is_adopted_after_invalid_grant() {
    let mock = Mock::with(&[]);
    let server = mock.clone().serve().await;
    let (_dir, file) = file_store();
    // This process holds refresh-0, which another process already spent: the store returns
    // the old session to the first read and the rotated one afterwards.
    mock.state().live_refresh = Some("refresh-9".into());
    let store = Arc::new(ScriptedStore::new(
        [
            session(&server, 0, "refresh-0"),
            session(&server, 0, "refresh-0"),
        ],
        &session(&server, 0, "refresh-9"),
        file,
    ));
    let mut source = TokenSource::load(http(), store.clone(), &server).unwrap();
    assert_eq!(source.access_token().await.unwrap(), "access-1");
    assert_eq!(
        mock.state().refreshes,
        1,
        "refreshed with the adopted refresh-9"
    );
    assert_eq!(
        store.load(&server).unwrap().unwrap().tokens.access_token,
        "access-1"
    );
}

#[tokio::test]
async fn a_session_signed_out_by_another_process_is_not_refreshed() {
    let mock = Mock::with(&[]);
    let server = mock.clone().serve().await;
    mock.state().live_refresh = Some("refresh-0".into());
    let (_dir, store) = file_store();
    store.save(&session(&server, 0, "refresh-0")).unwrap();
    let mut source = TokenSource::load(http(), store.clone(), &server).unwrap();
    store.delete(&server).unwrap();
    assert!(matches!(
        source.refresh().await,
        Err(AuthError::NotLoggedIn { .. })
    ));
    assert_eq!(mock.state().refreshes, 0);
    assert_eq!(store.load(&server).unwrap(), None, "not resurrected");
}

/// A store whose first loads answer from a script, then from the file store underneath.
#[derive(Debug)]
struct ScriptedStore {
    script: Mutex<VecDeque<Session>>,
    file: Arc<FileTokenStore>,
}

impl ScriptedStore {
    fn new<const N: usize>(
        script: [Session; N],
        stored: &Session,
        file: Arc<FileTokenStore>,
    ) -> Self {
        file.save(stored).unwrap();
        Self {
            script: Mutex::new(script.into()),
            file,
        }
    }
}

impl TokenStore for ScriptedStore {
    fn load(&self, server: &str) -> Result<Option<Session>, AuthError> {
        match self.script.lock().unwrap().pop_front() {
            Some(session) => Ok(Some(session)),
            None => self.file.load(server),
        }
    }
    fn save(&self, session: &Session) -> Result<(), AuthError> {
        self.file.save(session)
    }
    fn delete(&self, server: &str) -> Result<(), AuthError> {
        self.file.delete(server)
    }
}

#[tokio::test]
async fn a_session_without_a_refresh_token_expires() {
    let mock = Mock::with(&[]);
    let server = mock.clone().serve().await;
    let (_dir, store) = file_store();
    let mut no_refresh = session(&server, 0, "unused");
    no_refresh.tokens.refresh_token = None;
    store.save(&no_refresh).unwrap();
    let mut source = TokenSource::load(http(), store, &server).unwrap();
    assert!(matches!(
        source.refresh().await,
        Err(AuthError::SessionExpired)
    ));
}

#[tokio::test]
async fn without_a_session_the_user_is_told_to_log_in() {
    let (_dir, store) = file_store();
    let error = TokenSource::load(http(), store, "https://drive.example/").unwrap_err();
    assert!(
        matches!(&error, AuthError::NotLoggedIn { server } if server == "https://drive.example")
    );
    assert!(error.to_string().contains("rustdrive login"));
}

#[tokio::test]
async fn the_client_carries_the_fresh_token() {
    let mock = Mock::with(&[]);
    let server = mock.clone().serve().await;
    let (_dir, store) = file_store();
    store
        .save(&session(&server, now_secs() + 3_600, "refresh-0"))
        .unwrap();
    let mut source = TokenSource::load(http(), store, &server).unwrap();
    let client = source.client().await.unwrap();
    assert!(format!("{client:?}").contains(&server));
}

#[tokio::test]
async fn logout_forgets_the_session_and_revokes_the_refresh_token() {
    let mock = Mock::with(&[]);
    let server = mock.clone().serve().await;
    let (_dir, store) = file_store();
    store.save(&session(&server, 0, "refresh-7")).unwrap();
    let http = http();

    assert!(logout(&http, store.as_ref(), &server).await.unwrap());
    assert_eq!(store.load(&server).unwrap(), None);
    assert_eq!(mock.state().revoked, ["refresh-7"]);
    assert!(
        !logout(&http, store.as_ref(), &server).await.unwrap(),
        "nothing left to sign out of"
    );
}

#[tokio::test]
async fn a_failed_revocation_still_signs_out_locally() {
    let (_dir, store) = file_store();
    // Nothing listens on the discard port, so discovery of the issuer fails.
    let server = "http://127.0.0.1:9";
    store.save(&session(server, 0, "refresh-7")).unwrap();
    let result = logout(&http(), store.as_ref(), server).await;
    assert!(result.is_err());
    assert_eq!(store.load(server).unwrap(), None);
}

/// Wire compatibility with the real authorization server: the device authorization starts,
/// a poll before approval is pending, and revoking an unknown token is accepted.
#[tokio::test]
async fn pyloros_speaks_the_device_grant() {
    let (Ok(issuer), Ok(client_id)) = (
        std::env::var("RUSTDRIVE_TEST_PYLOROS_ISSUER"),
        std::env::var("RUSTDRIVE_TEST_PYLOROS_CLI_CLIENT_ID"),
    ) else {
        eprintln!(
            "skipped: RUSTDRIVE_TEST_PYLOROS_ISSUER or RUSTDRIVE_TEST_PYLOROS_CLI_CLIENT_ID is not set"
        );
        return;
    };
    let oidc = OidcClient::discover(http(), &issuer, client_id)
        .await
        .unwrap();
    let authorization = oidc
        .start_device_authorization("openid offline_access rustdrive:read")
        .await
        .unwrap();
    assert_ne!(authorization.user_code, "");
    assert!(authorization.expires_in > 0);
    assert_eq!(
        oidc.poll_device_token(&authorization).await.unwrap(),
        DevicePoll::Pending
    );
    assert!(oidc.revoke_refresh_token("not-a-real-token").await.unwrap());
}
