//! A stand-in OpenID issuer for tests and the CI smoke job, where no Pyloros runs: a discovery
//! document and a JWKS holding one RS256 key generated at start, and access tokens signed with
//! that key. The server verifies them exactly like Pyloros tokens; nothing in the product
//! changes, and no private key is ever written down.
//!
//! Point the server at it with `identity.issuer = <url>`, `identity.audience = AUDIENCE` and
//! `identity.roles_client_id = ROLES_CLIENT`.
//!
//! It also stands in for Pyloros' role read, which access keys and app passwords need (phase
//! 4a, decision C2): with `authz.pyloros.url = <url>` and any service client ID and secret,
//! `POST /api/v1/auth/oauth2/token` hands out a service token and
//! `GET /api/v1/users/{user_id}/roles` answers the organization roles of the tokens minted for
//! that user (404 for a user it minted none for). Rustdrive's role lookup asks only about UUID
//! subjects, so a credential's owner needs one.
//!
//! The quotas gate (`tests/quotas_gate.rs`) also reads plans from it, as from a Pyloros whose
//! entitlement listing accepts a service client: `GET /api/v1/admin/entitlements` answers the
//! plans given with [`TestIssuer::entitle`] (which organizations must be UUIDs for Rustdrive
//! to ask), and [`TestIssuer::set_down`] makes every route answer 503.

use std::collections::BTreeMap;
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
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

/// Subject → organization → role key, for every token minted.
type Grants = Arc<Mutex<BTreeMap<String, BTreeMap<String, String>>>>;

/// Organization → the plan of its active `rustdrive` entitlement.
type Plans = Arc<Mutex<BTreeMap<String, String>>>;

/// A running issuer. It serves until the process exits.
#[derive(Debug)]
pub struct TestIssuer {
    pub url: String,
    key: RsaKeyPair,
    grants: Grants,
    plans: Plans,
    down: Arc<AtomicBool>,
}

impl TestIssuer {
    /// Generates a key and serves discovery and the JWKS on `listener`, on a thread of its own.
    pub fn start(listener: TcpListener) -> Arc<Self> {
        let url = format!("http://{}", listener.local_addr().expect("issuer address"));
        let issuer = Arc::new(Self {
            url,
            key: RsaKeyPair::generate(KeySize::Rsa2048).expect("generate RSA key"),
            grants: Grants::default(),
            plans: Plans::default(),
            down: Arc::default(),
        });
        let discovery = json!({ "issuer": issuer.url, "jwks_uri": format!("{}/jwks", issuer.url) });
        let jwks = json!({ "keys": [issuer.jwk()] });
        listener
            .set_nonblocking(true)
            .expect("non-blocking listener");
        let serving = issuer.clone();
        std::thread::spawn(move || serve(listener, discovery, jwks, &serving));
        issuer
    }

    /// Grants `org` an active `rustdrive` entitlement to `plan`, replacing the one it had.
    #[allow(dead_code, reason = "only the quotas gate grants plans")]
    pub fn entitle(&self, org: &str, plan: &str) {
        let mut plans = self.plans.lock().expect("plans lock");
        plans.insert(org.to_owned(), plan.to_owned());
    }

    /// An outage: every route answers 503 until it ends.
    #[allow(dead_code, reason = "only the quotas gate takes the issuer down")]
    pub fn set_down(&self, down: bool) {
        self.down.store(down, Ordering::Release);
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

    /// A token for `subject`, an admin of `org` with the admin scope who also holds the
    /// install permission `drive.operator.read` there, as Pyloros puts a role-derived
    /// permission in `org_permissions` (tui-console K11): the operator of a server whose
    /// `operator.org_id` is `org`.
    #[allow(
        dead_code,
        reason = "only the test_issuer example mints operator tokens"
    )]
    pub fn operator_token(&self, subject: &str, org: &str, lifetime: Duration) -> String {
        self.admin_token_with("drive.operator.read", subject, org, lifetime)
    }

    /// A token for `subject`, an admin of `org` who may also place legal holds
    /// (`drive.admin.legal_hold`, which the admin role does not imply).
    #[allow(dead_code, reason = "only the retention tests place holds")]
    pub fn counsel_token(&self, subject: &str, org: &str, lifetime: Duration) -> String {
        self.admin_token_with("drive.admin.legal_hold", subject, org, lifetime)
    }

    /// An admin token for `org` whose `org_permissions` hold `permission` there.
    fn admin_token_with(
        &self,
        permission: &str,
        subject: &str,
        org: &str,
        lifetime: Duration,
    ) -> String {
        let scopes = "rustdrive:read rustdrive:write rustdrive:admin";
        let mut claims = self.claims(AUDIENCE, subject, org, "admin", scopes, lifetime);
        // Per-organization claims replace the global ones for that organization.
        claims["org_roles"] = json!({ org: [format!("{ROLES_CLIENT}:admin")] });
        claims["org_permissions"] = json!({ org: [permission] });
        self.sign(&claims)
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
        self.sign(&self.claims(audience, subject, org, role, scope, lifetime))
    }

    /// The claims of a token for `subject` with `role` in `org`; records the grant for the
    /// role read.
    fn claims(
        &self,
        audience: &str,
        subject: &str,
        org: &str,
        role: &str,
        scope: &str,
        lifetime: Duration,
    ) -> Value {
        self.grants
            .lock()
            .expect("grants lock")
            .entry(subject.to_owned())
            .or_default()
            .insert(org.to_owned(), role.to_owned());
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after 1970")
            .as_secs();
        json!({
            "iss": self.url,
            "aud": audience,
            "sub": subject,
            "iat": now,
            "exp": now + lifetime.as_secs(),
            "org": { "id": org },
            "roles": [format!("{ROLES_CLIENT}:{role}")],
            "scope": scope,
        })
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

/// Pyloros' answer to the role read: the user's roles by organization.
fn roles_of(grants: &Grants, user: &str) -> Option<Value> {
    let grants = grants.lock().expect("grants lock");
    let org_roles: BTreeMap<&str, [&str; 1]> = grants
        .get(user)?
        .iter()
        .map(|(org, role)| (org.as_str(), [role.as_str()]))
        .collect();
    Some(json!({ "user_id": user, "roles": [], "org_roles": org_roles }))
}

/// Pyloros' answer to the entitlement listing filtered by organization.
fn entitlements_of(plans: &Plans, org: Option<&String>) -> Value {
    let plans = plans.lock().expect("plans lock");
    let grants: Vec<Value> = org
        .and_then(|org| plans.get(org).map(|plan| (org, plan)))
        .map(|(org, plan)| {
            json!({
                "id": format!("entitlement-{plan}"), "product_key": "rustdrive", "plan": plan,
                "status": "active", "organization_id": org, "user_id": null,
                "expires_at": null, "revoked_at": null,
            })
        })
        .into_iter()
        .collect();
    json!({ "total": grants.len(), "entitlements": grants })
}

fn serve(listener: TcpListener, discovery: Value, jwks: Value, issuer: &TestIssuer) {
    use axum::extract::{Path, Query, Request};
    use axum::http::StatusCode;
    use axum::middleware::Next;
    use axum::response::IntoResponse as _;

    let (grants, plans, down) = (
        issuer.grants.clone(),
        issuer.plans.clone(),
        issuer.down.clone(),
    );

    let token = json!({
        "access_token": "test-issuer-service-token",
        "token_type": "Bearer",
        "expires_in": 3600,
    });
    let roles = move |Path(user): Path<String>| async move {
        match roles_of(&grants, &user) {
            Some(body) => axum::Json(body).into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        }
    };
    let entitlements = move |Query(query): Query<BTreeMap<String, String>>| async move {
        axum::Json(entitlements_of(&plans, query.get("organization_id")))
    };
    let outage = move |request: Request, next: Next| {
        let down = down.load(Ordering::Acquire);
        async move {
            if down {
                StatusCode::SERVICE_UNAVAILABLE.into_response()
            } else {
                next.run(request).await
            }
        }
    };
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
            )
            .route(
                "/api/v1/auth/oauth2/token",
                axum::routing::post(move || async move { axum::Json(token) }),
            )
            .route("/api/v1/users/{user_id}/roles", axum::routing::get(roles))
            .route(
                "/api/v1/admin/entitlements",
                axum::routing::get(entitlements),
            )
            .layer(axum::middleware::from_fn(outage));
        let listener = tokio::net::TcpListener::from_std(listener).expect("issuer listener");
        axum::serve(listener, app).await.expect("serve issuer");
    });
}
