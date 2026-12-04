//! A fake Pyloros issuer for the verifier tests: discovery, a JWKS the test can rotate or
//! break, and an introspection endpoint. Keys are generated per test, so no private key is
//! committed.
#![allow(dead_code, reason = "shared by several test binaries")]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::KeySize;
use aws_lc_rs::signature::{KeyPair as _, RSA_PKCS1_SHA256, RsaKeyPair};
use axum::extract::{OriginalUri, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde_json::{Value, json};

pub const AUDIENCE: &str = "rustdrive-api";
pub const ROLES_CLIENT: &str = "cyb_roles";
pub const INTROSPECTION_ID: &str = "rustdrive-service";
pub const INTROSPECTION_SECRET: &str = "s3cret";

fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn now() -> i64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    i64::try_from(secs).unwrap()
}

/// Distinct RSA keys, generated once per test binary (key generation is slow in debug builds).
const KEY_SLOTS: usize = 3;

fn key_pool() -> &'static [RsaKeyPair] {
    static POOL: OnceLock<Vec<RsaKeyPair>> = OnceLock::new();
    POOL.get_or_init(|| {
        (0..KEY_SLOTS)
            .map(|_| RsaKeyPair::generate(KeySize::Rsa2048).unwrap())
            .collect()
    })
}

/// An RS256 signing key with a key ID.
pub struct Signer {
    pub kid: String,
    pair: &'static RsaKeyPair,
}

impl Signer {
    /// The key in `slot` (0, 1 or 2) under key ID `kid`. Different slots are different keys.
    pub fn new(kid: &str, slot: usize) -> Self {
        Self {
            kid: kid.to_owned(),
            pair: &key_pool()[slot],
        }
    }

    /// The public key as a JWK.
    pub fn jwk(&self) -> Value {
        let public = self.pair.public_key();
        json!({
            "kty": "RSA",
            "use": "sig",
            "alg": "RS256",
            "kid": self.kid,
            "n": b64(public.modulus().big_endian_without_leading_zero()),
            "e": b64(public.exponent().big_endian_without_leading_zero()),
        })
    }

    /// A compact JWS over `claims`, with this key's ID in the header.
    pub fn sign(&self, claims: &Value) -> String {
        self.sign_as(&self.kid, claims)
    }

    /// Signs with this key but names `kid` in the header.
    pub fn sign_as(&self, kid: &str, claims: &Value) -> String {
        let header = json!({"alg": "RS256", "typ": "JWT", "kid": kid});
        let input = format!(
            "{}.{}",
            b64(header.to_string().as_bytes()),
            b64(claims.to_string().as_bytes())
        );
        let mut sig = vec![0; self.pair.public_modulus_len()];
        self.pair
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                input.as_bytes(),
                &mut sig,
            )
            .unwrap();
        format!("{input}.{}", b64(&sig))
    }
}

/// A token with an arbitrary header and signature (for algorithm-confusion tests).
pub fn unsigned_token(header: &Value, claims: &Value, signature: &[u8]) -> String {
    format!(
        "{}.{}.{}",
        b64(header.to_string().as_bytes()),
        b64(claims.to_string().as_bytes()),
        b64(signature)
    )
}

#[derive(Default)]
struct IssuerState {
    issuer: String,
    jwks: Mutex<Value>,
    jwks_fetches: AtomicUsize,
    jwks_broken: AtomicBool,
    /// How long the JWKS endpoint waits before answering (a black-holed issuer).
    jwks_stall: Mutex<Duration>,
    /// The path discovery names as `jwks_uri`; the other JWKS path answers 404.
    jwks_path: Mutex<&'static str>,
    discovery_fetches: AtomicUsize,
    discovery_broken: AtomicBool,
    /// Introspection answers by token; unknown tokens are inactive.
    introspection: Mutex<Vec<(String, Value)>>,
    introspections: AtomicUsize,
}

/// A running fake issuer.
#[derive(Clone)]
pub struct FakeIssuer {
    pub url: String,
    state: Arc<IssuerState>,
}

impl FakeIssuer {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(IssuerState {
            issuer: url.clone(),
            jwks: Mutex::new(json!({"keys": []})),
            jwks_path: Mutex::new("/jwks"),
            ..IssuerState::default()
        });
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/jwks", get(jwks))
            .route("/jwks-v2", get(jwks))
            .route("/introspect", post(introspect))
            .with_state(state.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url, state }
    }

    /// Publishes exactly these keys.
    pub fn publish(&self, signers: &[&Signer]) {
        let keys: Vec<Value> = signers.iter().map(|s| s.jwk()).collect();
        *self.state.jwks.lock().unwrap() = json!({ "keys": keys });
    }

    /// Makes the JWKS endpoint answer 500 (`true`) or work again.
    pub fn break_jwks(&self, broken: bool) {
        self.state.jwks_broken.store(broken, Ordering::SeqCst);
    }

    /// Makes the JWKS endpoint wait `stall` before answering.
    pub fn stall_jwks(&self, stall: Duration) {
        *self.state.jwks_stall.lock().unwrap() = stall;
    }

    /// Moves the JWKS to another path: discovery names the new one, the old one answers 404.
    pub fn move_jwks(&self) {
        *self.state.jwks_path.lock().unwrap() = "/jwks-v2";
    }

    /// Makes the discovery endpoint answer 500 (`true`) or work again.
    pub fn break_discovery(&self, broken: bool) {
        self.state.discovery_broken.store(broken, Ordering::SeqCst);
    }

    pub fn discovery_fetches(&self) -> usize {
        self.state.discovery_fetches.load(Ordering::SeqCst)
    }

    pub fn jwks_fetches(&self) -> usize {
        self.state.jwks_fetches.load(Ordering::SeqCst)
    }

    pub fn introspections(&self) -> usize {
        self.state.introspections.load(Ordering::SeqCst)
    }

    /// Introspection reports `token` active with `claims`.
    pub fn activate(&self, token: &str, claims: Value) {
        self.state
            .introspection
            .lock()
            .unwrap()
            .push((token.to_owned(), claims));
    }

    /// Claims of a valid Pyloros access token for `sub` in organization `org` with `role`.
    pub fn claims(&self, sub: &str, org: &str, role: &str) -> Value {
        json!({
            "iss": self.url,
            "aud": AUDIENCE,
            "sub": sub,
            "iat": now(),
            "exp": now() + 300,
            "org": {"id": org},
            "orgs": [{"id": org}],
            "roles": [],
            "permissions": [],
            "org_roles": {org: [format!("{ROLES_CLIENT}:{role}")]},
            "org_permissions": {},
            "scope": "openid rustdrive:read rustdrive:write",
        })
    }
}

async fn discovery(State(state): State<Arc<IssuerState>>) -> Response {
    state.discovery_fetches.fetch_add(1, Ordering::SeqCst);
    if state.discovery_broken.load(Ordering::SeqCst) {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let base = &state.issuer;
    let jwks_path = *state.jwks_path.lock().unwrap();
    Json(json!({
        "issuer": base,
        "jwks_uri": format!("{base}{jwks_path}"),
        "introspection_endpoint": format!("{base}/introspect"),
    }))
    .into_response()
}

async fn jwks(State(state): State<Arc<IssuerState>>, OriginalUri(uri): OriginalUri) -> Response {
    state.jwks_fetches.fetch_add(1, Ordering::SeqCst);
    let stall = *state.jwks_stall.lock().unwrap();
    tokio::time::sleep(stall).await;
    if uri.path() != *state.jwks_path.lock().unwrap() {
        return StatusCode::NOT_FOUND.into_response();
    }
    if state.jwks_broken.load(Ordering::SeqCst) {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    Json(state.jwks.lock().unwrap().clone()).into_response()
}

async fn introspect(
    State(state): State<Arc<IssuerState>>,
    headers: HeaderMap,
    Form(form): Form<Vec<(String, String)>>,
) -> Response {
    state.introspections.fetch_add(1, Ordering::SeqCst);
    let expected = format!(
        "Basic {}",
        STANDARD.encode(format!("{INTROSPECTION_ID}:{INTROSPECTION_SECRET}"))
    );
    if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some(expected.as_str()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let token = form
        .iter()
        .find(|(k, _)| k == "token")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    let known = state.introspection.lock().unwrap().clone();
    let body = match known.into_iter().find(|(t, _)| *t == token) {
        Some((_, mut claims)) => {
            claims["active"] = json!(true);
            claims
        }
        None => json!({"active": false}),
    };
    Json(body).into_response()
}
