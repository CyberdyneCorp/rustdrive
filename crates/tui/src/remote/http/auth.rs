//! Signing in over 4b's `auth` module: the session `rustdrive login` stored, the device flow
//! for the login screen (its session saved to the same store), and `GET /v1/me`.

use std::sync::Mutex;
use std::time::Duration;

use rustdrive_client::auth::{AuthError, LoginOptions, PendingLogin, TokenSource, start_login};
use serde::Deserialize;
use tokio::sync::watch;

use super::{HttpConfig, HttpRemote, lock};
use crate::remote::{Caller, DeviceCode, RemoteError, RemoteResult};

/// The stored session for the configured server; `None` when there is none.
pub(super) fn stored_session(
    http: &reqwest::Client,
    config: &HttpConfig,
) -> RemoteResult<Option<TokenSource>> {
    match TokenSource::load(http.clone(), config.store.clone(), &config.server) {
        Ok(source) => Ok(Some(source)),
        Err(AuthError::NotLoggedIn { .. }) => Ok(None),
        Err(error) => Err(remote_error(error)),
    }
}

/// How the UI reacts to a sign-in failure.
pub(super) fn remote_error(error: AuthError) -> RemoteError {
    let message = error.to_string();
    match error {
        AuthError::NotLoggedIn { .. } | AuthError::SessionExpired => RemoteError::Unauthenticated,
        AuthError::AccessDenied => RemoteError::Forbidden { message },
        // The token endpoint answers 400 for an expired code and other OAuth errors.
        AuthError::ExpiredCode | AuthError::OAuth { .. } => RemoteError::Rejected {
            status: 400,
            message,
        },
        AuthError::Discovery(_) => RemoteError::Protocol { message },
        AuthError::Store(_) => RemoteError::Local { message },
        AuthError::Http(error) => error.into(),
    }
}

/// The device flow in progress. Every [`HttpRemote::begin_login`] is a new attempt; a wait for an
/// older one stops as soon as a newer one begins, so a superseded code never signs anyone in.
#[derive(Debug)]
pub(super) struct Login {
    /// The latest attempt's number.
    attempt: watch::Sender<u64>,
    /// The device authorization of that attempt, until its wait takes it.
    pending: Mutex<Option<(u64, PendingLogin)>>,
}

impl Default for Login {
    fn default() -> Self {
        Self {
            attempt: watch::Sender::new(0),
            pending: Mutex::new(None),
        }
    }
}

impl Login {
    fn is_current(&self, attempt: u64) -> bool {
        *self.attempt.borrow() == attempt
    }
}

impl HttpRemote {
    /// Discovers the issuer through the server and starts a device authorization. Only the URL
    /// and user code leave: the device code stays in [`Login`]. An `admin` sign-in also asks for
    /// the `rustdrive:admin` scope (K22).
    pub(super) async fn begin_login(&self, admin: bool) -> RemoteResult<DeviceCode> {
        let mut attempt = 0;
        self.login.attempt.send_modify(|n| {
            *n += 1;
            attempt = *n;
        });
        let options = LoginOptions {
            server: self.config.server.clone(),
            scope: LoginOptions::login_scope(admin),
            ..LoginOptions::default()
        };
        let pending = start_login(&self.http, &options)
            .await
            .map_err(remote_error)?;
        let code = device_code(&pending);
        if self.login.is_current(attempt) {
            *lock(&self.login.pending) = Some((attempt, pending));
        }
        Ok(code)
    }

    /// Waits for the user's decision, saves the session where `rustdrive login` would, and
    /// signs in with it. A newer attempt ends the wait without signing in.
    pub(super) async fn complete_login(&self) -> RemoteResult<()> {
        let (attempt, pending) =
            lock(&self.login.pending)
                .take()
                .ok_or_else(|| RemoteError::Protocol {
                    message: "no sign-in is in progress".into(),
                })?;
        let mut newer = self.login.attempt.subscribe();
        let session = tokio::select! {
            finished = pending.finish() => finished.map_err(remote_error)?,
            _ = newer.wait_for(|n| *n != attempt) => return Err(superseded()),
        };
        if !self.login.is_current(attempt) {
            return Err(superseded());
        }
        self.config.store.save(&session).map_err(remote_error)?;
        let source = TokenSource::load(
            self.http.clone(),
            self.config.store.clone(),
            &self.config.server,
        )
        .map_err(remote_error)?;
        *self.tokens.lock().await = Some(source);
        Ok(())
    }
}

/// What the login screen shows: the URL and user code, never the device code.
fn device_code(pending: &PendingLogin) -> DeviceCode {
    let authorization = pending.authorization();
    DeviceCode {
        verification_uri: authorization.verification_uri.clone(),
        verification_uri_complete: authorization.verification_uri_complete.clone(),
        user_code: authorization.user_code.clone(),
        expires_in: Duration::from_secs(authorization.expires_in),
    }
}

fn superseded() -> RemoteError {
    RemoteError::Protocol {
        message: "a newer sign-in replaced this one".into(),
    }
}

/// The fields of `GET /v1/me` the TUI reads. `installPermissions` is optional: a server without
/// the operator API (or older than it) does not send it, and then nothing is granted.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MeAnswer {
    subject: String,
    #[serde(default)]
    roles: Vec<String>,
    #[serde(default)]
    permissions: Vec<String>,
    #[serde(default)]
    scopes: Vec<String>,
    #[serde(default)]
    install_permissions: Vec<String>,
}

/// `GET /v1/me`: who the caller is, and their roles, permissions, scopes and installation
/// permissions (K8). Read as JSON here rather than through `Client::get_me`, so the optional
/// `installPermissions` is kept whether or not the API types know it yet.
pub(super) async fn me(
    http: &reqwest::Client,
    server: &str,
    token: &str,
    org: Option<&str>,
) -> RemoteResult<Caller> {
    let url = format!("{}/v1/me", server.trim_end_matches('/'));
    let mut request = http.get(url).bearer_auth(token);
    if let Some(org) = org {
        request = request.header("x-rustdrive-tenant", org);
    }
    let response = request
        .send()
        .await
        .map_err(rustdrive_client::Error::from)?;
    if !response.status().is_success() {
        return Err(error_answer(response).await);
    }
    let status = response.status().as_u16();
    let body = response
        .bytes()
        .await
        .map_err(rustdrive_client::Error::from)?;
    let me: MeAnswer = serde_json::from_slice(&body).map_err(|e| RemoteError::Protocol {
        message: format!("GET /v1/me (HTTP {status}): {e}"),
    })?;
    let set = |items: Vec<String>| items.into_iter().collect();
    Ok(Caller {
        subject: me.subject,
        permissions: set(me.permissions),
        roles: set(me.roles),
        scopes: set(me.scopes),
        install: set(me.install_permissions),
    })
}

/// An error answer of `GET /v1/me`, classified as the client classifies any other: a
/// problem+json body by its code (with `Retry-After`), anything else by its status.
async fn error_answer(response: reqwest::Response) -> RemoteError {
    let status = response.status().as_u16();
    let retry_after = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse().ok())
        .map(Duration::from_secs);
    let body = response.bytes().await.unwrap_or_default();
    let error = match serde_json::from_slice::<rustdrive_client::types::Problem>(&body) {
        Ok(problem) => rustdrive_client::Error::Api(Box::new(rustdrive_client::ApiError {
            problem,
            retry_after,
        })),
        Err(_) => rustdrive_client::Error::UnexpectedStatus {
            status,
            body: String::from_utf8_lossy(&body).chars().take(200).collect(),
        },
    };
    error.into()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use axum::extract::{Form, State};
    use axum::response::{IntoResponse, Response};
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use rustdrive_client::auth::{FileTokenStore, TokenStore};
    use rustdrive_client::resume::ResumeCache;
    use serde_json::json;

    use super::*;
    use crate::remote::http::HttpConfig;

    const DEVICE_CODE: &str = "device-code-secret";
    const ACCESS_TOKEN: &str = "access-token-secret";
    const REFRESH_TOKEN: &str = "refresh-token-secret";

    /// A mock server that is its own issuer: protected-resource document, OpenID
    /// configuration, device authorization, and a token endpoint that approves the first poll.
    async fn serve() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route(
                "/.well-known/oauth-protected-resource",
                get(|State(base): State<String>| async move {
                    Json(json!({
                        "resource": base,
                        "authorization_servers": [base],
                        "rustdrive_cli_client_id": "rustdrive-cli",
                    }))
                }),
            )
            .route(
                "/.well-known/openid-configuration",
                get(|State(base): State<String>| async move {
                    Json(json!({
                        "issuer": base,
                        "token_endpoint": format!("{base}/token"),
                        "device_authorization_endpoint": format!("{base}/device"),
                    }))
                }),
            )
            .route("/device", post(device))
            .route("/token", post(token))
            .with_state(base.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        base
    }

    /// The device authorization. It echoes the scope asked for in `verification_uri_complete`,
    /// so a test can see what a sign-in requested.
    async fn device(
        State(base): State<String>,
        Form(form): Form<HashMap<String, String>>,
    ) -> Json<serde_json::Value> {
        Json(json!({
            "device_code": DEVICE_CODE,
            "user_code": "WDJB-MJHT",
            "verification_uri": format!("{base}/activate"),
            "verification_uri_complete": format!("{base}/activate?scope={}", form["scope"]),
            "expires_in": 600,
            "interval": 1,
        }))
    }

    async fn token(Form(form): Form<HashMap<String, String>>) -> Response {
        assert_eq!(form["device_code"], DEVICE_CODE);
        Json(json!({
            "access_token": ACCESS_TOKEN,
            "token_type": "Bearer",
            "expires_in": 300,
            "refresh_token": REFRESH_TOKEN,
        }))
        .into_response()
    }

    fn remote(base: &str, store: Arc<FileTokenStore>, dir: &std::path::Path) -> Arc<HttpRemote> {
        let config = HttpConfig {
            server: base.to_owned(),
            org: None,
            store,
            resume: ResumeCache::new(dir.join("uploads.json")),
            queue_file: dir.join("tui-queue.json"),
            start_dir: dir.to_owned(),
            state_dir: Some(dir.join("state")),
        };
        Arc::new(HttpRemote::new(config).unwrap())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_approved_device_flow_is_stored_and_signs_in_and_a_newer_one_supersedes_the_old_wait()
     {
        let base = serve().await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(FileTokenStore::new(dir.path().join("tokens.json")));
        let remote = remote(&base, Arc::clone(&store), dir.path());
        assert!(!remote.signed_in());

        let code = remote.begin_login(false).await.unwrap();
        assert_eq!(code.user_code, "WDJB-MJHT");
        assert_eq!(code.verification_uri, format!("{base}/activate"));
        // The waiting attempt takes its device code; then Enter asks for a fresh one.
        let first = tokio::spawn({
            let remote = Arc::clone(&remote);
            async move { remote.complete_login().await }
        });
        while lock(&remote.login.pending).is_some() {
            tokio::task::yield_now().await;
        }
        remote.begin_login(false).await.unwrap();
        let superseded = first.await.unwrap();
        assert!(
            matches!(&superseded, Err(RemoteError::Protocol { message }) if message.contains("newer")),
            "{superseded:?}"
        );
        assert!(!remote.signed_in(), "the old wait signed nobody in");
        assert!(store.load(&base).unwrap().is_none());

        remote.complete_login().await.unwrap();
        assert!(remote.signed_in());
        let session = store.load(&base).unwrap().expect("a stored session");
        assert_eq!(session.tokens.access_token, ACCESS_TOKEN);
        assert_eq!(session.tokens.refresh_token.as_deref(), Some(REFRESH_TOKEN));
        assert_eq!(session.server, base);
    }

    /// What reaches the screens holds no credential, whatever the flow handled.
    #[tokio::test]
    async fn the_device_code_never_reaches_the_screens() {
        let base = serve().await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(FileTokenStore::new(dir.path().join("tokens.json")));
        let remote = remote(&base, store, dir.path());
        let code = remote.begin_login(false).await.unwrap();
        let shown = format!("{code:?}");
        assert!(!shown.contains(DEVICE_CODE), "{shown}");
        let caller = Caller {
            subject: "user-1".into(),
            ..Caller::default()
        };
        let shown = format!("{caller:?}");
        for secret in [DEVICE_CODE, ACCESS_TOKEN, REFRESH_TOKEN] {
            assert!(!shown.contains(secret));
        }
    }

    /// The scope the mock issuer was asked for, from the code it answered.
    fn scope_asked(code: &DeviceCode) -> String {
        let complete = code.verification_uri_complete.as_deref().unwrap_or("");
        complete.split("scope=").nth(1).unwrap_or("").to_owned()
    }

    #[tokio::test]
    async fn only_the_admin_sign_in_asks_for_the_admin_scope() {
        let base = serve().await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(FileTokenStore::new(dir.path().join("tokens.json")));
        let remote = remote(&base, store, dir.path());
        let plain = scope_asked(&remote.begin_login(false).await.unwrap());
        assert!(plain.contains("rustdrive:read"), "{plain}");
        assert!(!plain.contains("rustdrive:admin"), "{plain}");
        let admin = scope_asked(&remote.begin_login(true).await.unwrap());
        assert!(admin.contains("rustdrive:read"), "{admin}");
        assert!(admin.split(' ').any(|s| s == "rustdrive:admin"), "{admin}");
    }

    /// `GET /v1/me` of a server with the operator API: the install permissions arrive.
    async fn serve_me(answer: serde_json::Value, status: u16) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/v1/me",
            get(move || {
                let answer = answer.clone();
                async move {
                    let status = axum::http::StatusCode::from_u16(status).unwrap();
                    let headers = [
                        ("content-type", "application/problem+json"),
                        ("retry-after", "7"),
                    ];
                    if status.is_success() {
                        (status, Json(answer)).into_response()
                    } else {
                        (status, headers, answer.to_string()).into_response()
                    }
                }
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        base
    }

    #[tokio::test]
    async fn me_reads_roles_scopes_and_install_permissions_when_present() {
        let base = serve_me(
            json!({
                "subject": "op", "tenantId": uuid::Uuid::nil(), "roles": ["admin"],
                "permissions": ["drive.admin.jobs"], "scopes": ["rustdrive:admin"],
                "installPermissions": ["drive.operator.read"],
            }),
            200,
        )
        .await;
        let caller = me(&reqwest::Client::new(), &base, "t", Some("org"))
            .await
            .unwrap();
        assert_eq!(caller.subject, "op");
        assert!(caller.roles.contains("admin"));
        assert!(caller.permissions.contains("drive.admin.jobs"));
        assert!(caller.scopes.contains("rustdrive:admin"));
        assert!(caller.install.contains("drive.operator.read"));
    }

    #[tokio::test]
    async fn a_server_without_install_permissions_grants_none() {
        let (_, base) = crate::remote::http::test_server::serve().await;
        let caller = me(
            &reqwest::Client::new(),
            &base,
            crate::remote::http::test_server::ADMIN,
            None,
        )
        .await
        .unwrap();
        assert!(caller.roles.contains("admin"), "{caller:?}");
        assert!(caller.install.is_empty());
    }

    #[tokio::test]
    async fn an_undetermined_me_is_unavailable_never_a_denial() {
        let problem = json!({
            "type": "about:blank", "title": "Role claims missing", "status": 503,
            "code": "role_claims_missing",
        });
        let base = serve_me(problem, 503).await;
        let error = me(&reqwest::Client::new(), &base, "t", None)
            .await
            .unwrap_err();
        assert_eq!(
            error,
            RemoteError::Unavailable {
                retry_after: Some(Duration::from_secs(7))
            }
        );
    }

    #[test]
    fn sign_in_failures_map_to_the_reaction_the_ui_needs() {
        let server = || "https://drive.example.com".to_owned();
        assert_eq!(
            remote_error(AuthError::NotLoggedIn { server: server() }),
            RemoteError::Unauthenticated
        );
        assert_eq!(
            remote_error(AuthError::SessionExpired),
            RemoteError::Unauthenticated
        );
        assert!(matches!(
            remote_error(AuthError::AccessDenied),
            RemoteError::Forbidden { .. }
        ));
        assert!(matches!(
            remote_error(AuthError::ExpiredCode),
            RemoteError::Rejected { status: 400, .. }
        ));
        assert!(matches!(
            remote_error(AuthError::Discovery("insecure".into())),
            RemoteError::Protocol { .. }
        ));
        assert!(matches!(
            remote_error(AuthError::Store("locked".into())),
            RemoteError::Local { .. }
        ));
        let unavailable = rustdrive_client::Error::UnexpectedStatus {
            status: 503,
            body: String::new(),
        };
        assert_eq!(
            remote_error(AuthError::Http(unavailable)),
            RemoteError::Unavailable { retry_after: None }
        );
    }
}
