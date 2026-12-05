//! A stand-in OpenID issuer for tests and the CI smoke job, where no Pyloros runs: a discovery
//! document and a JWKS holding one RS256 key generated at start, and access tokens signed with
//! that key. The server verifies them exactly like Pyloros tokens; nothing in the product
//! changes, and no private key is ever written down.
//!
//! Point the server at it with `identity.issuer = <url>`, `identity.audience = AUDIENCE` and
//! `identity.roles_client_id = ROLES_CLIENT`.

use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::KeySize;
use aws_lc_rs::signature::{KeyPair as _, RSA_PKCS1_SHA256, RsaKeyPair};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};

/// The `aud` of every token.
pub const AUDIENCE: &str = "rustdrive-api";
/// The roles client: tokens carry `<ROLES_CLIENT>:member` or `<ROLES_CLIENT>:admin`.
pub const ROLES_CLIENT: &str = "rustdrive-test";
const KID: &str = "test-issuer-1";

/// A running issuer. It serves until the process exits.
#[derive(Debug)]
pub struct TestIssuer {
    pub url: String,
    key: RsaKeyPair,
}

impl TestIssuer {
    /// Generates a key and serves discovery and the JWKS on `listener`, on a thread of its own.
    pub fn start(listener: TcpListener) -> Arc<Self> {
        let url = format!("http://{}", listener.local_addr().expect("issuer address"));
        let issuer = Arc::new(Self {
            url,
            key: RsaKeyPair::generate(KeySize::Rsa2048).expect("generate RSA key"),
        });
        let discovery = json!({ "issuer": issuer.url, "jwks_uri": format!("{}/jwks", issuer.url) });
        let jwks = json!({ "keys": [issuer.jwk()] });
        listener
            .set_nonblocking(true)
            .expect("non-blocking listener");
        std::thread::spawn(move || serve(listener, discovery, jwks));
        issuer
    }

    /// A token for `subject`, a member of `org`, with the read and write scopes, valid for
    /// `lifetime`.
    pub fn member_token(&self, subject: &str, org: &str, lifetime: Duration) -> String {
        self.token(
            subject,
            org,
            "member",
            "rustdrive:read rustdrive:write",
            lifetime,
        )
    }

    /// A token for `subject`, an admin of `org`, with the read, write and admin scopes, valid
    /// for `lifetime`.
    pub fn admin_token(&self, subject: &str, org: &str, lifetime: Duration) -> String {
        let scopes = "rustdrive:read rustdrive:write rustdrive:admin";
        self.token(subject, org, "admin", scopes, lifetime)
    }

    fn token(
        &self,
        subject: &str,
        org: &str,
        role: &str,
        scope: &str,
        lifetime: Duration,
    ) -> String {
        self.token_for(AUDIENCE, subject, org, role, scope, lifetime)
    }

    /// A member token for `audience` with `scope`, valid for ten minutes: `rustdrive-mcp` for
    /// the mcp role (phase 4b C3).
    #[allow(
        dead_code,
        reason = "the test_issuer example shares this module and mints api tokens only"
    )]
    pub fn member_token_for(
        &self,
        audience: &str,
        subject: &str,
        org: &str,
        scope: &str,
    ) -> String {
        let lifetime = Duration::from_secs(600);
        self.token_for(audience, subject, org, "member", scope, lifetime)
    }

    fn token_for(
        &self,
        audience: &str,
        subject: &str,
        org: &str,
        role: &str,
        scope: &str,
        lifetime: Duration,
    ) -> String {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after 1970")
            .as_secs();
        self.sign(&json!({
            "iss": self.url,
            "aud": audience,
            "sub": subject,
            "iat": now,
            "exp": now + lifetime.as_secs(),
            "org": { "id": org },
            "roles": [format!("{ROLES_CLIENT}:{role}")],
            "scope": scope,
        }))
    }

    fn jwk(&self) -> Value {
        let public = self.key.public_key();
        json!({
            "kty": "RSA",
            "use": "sig",
            "alg": "RS256",
            "kid": KID,
            "n": b64(public.modulus().big_endian_without_leading_zero()),
            "e": b64(public.exponent().big_endian_without_leading_zero()),
        })
    }

    fn sign(&self, claims: &Value) -> String {
        let header = json!({ "alg": "RS256", "typ": "JWT", "kid": KID });
        let input = format!(
            "{}.{}",
            b64(header.to_string().as_bytes()),
            b64(claims.to_string().as_bytes())
        );
        let mut signature = vec![0; self.key.public_modulus_len()];
        self.key
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                input.as_bytes(),
                &mut signature,
            )
            .expect("sign token");
        format!("{input}.{}", b64(&signature))
    }
}

fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

fn serve(listener: TcpListener, discovery: Value, jwks: Value) {
    let runtime = tokio::runtime::Runtime::new().expect("issuer runtime");
    runtime.block_on(async move {
        let app = axum::Router::new()
            .route(
                "/.well-known/openid-configuration",
                axum::routing::get(move || async move { axum::Json(discovery) }),
            )
            .route(
                "/jwks",
                axum::routing::get(move || async move { axum::Json(jwks) }),
            );
        let listener = tokio::net::TcpListener::from_std(listener).expect("issuer listener");
        axum::serve(listener, app).await.expect("serve issuer");
    });
}
