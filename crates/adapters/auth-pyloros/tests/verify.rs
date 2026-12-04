//! Token verification against a local JWKS fixture (task 4.1): valid, expired, wrong
//! audience, bad signature, rotated key, and the introspection fallback.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod common;

use std::time::{Duration, Instant};

use common::{
    AUDIENCE, FakeIssuer, INTROSPECTION_ID, INTROSPECTION_SECRET, ROLES_CLIENT, Signer, now,
    unsigned_token,
};
use rustdrive_application::ErrorCode;
use rustdrive_application::ports::AuthPort;
use rustdrive_auth_pyloros::{IntrospectionCredentials, PylorosAuth, PylorosConfig};
use rustdrive_domain::{OrgId, Role, Scope, SubjectId};
use serde_json::{Value, json};

fn config(issuer: &FakeIssuer) -> PylorosConfig {
    PylorosConfig::new(&issuer.url, AUDIENCE, ROLES_CLIENT)
}

fn with_introspection(mut config: PylorosConfig) -> PylorosConfig {
    config.introspection = Some(IntrospectionCredentials {
        client_id: INTROSPECTION_ID.into(),
        client_secret: INTROSPECTION_SECRET.into(),
    });
    config
}

/// A verifier without the unknown-kid throttle, so a rotation is picked up at once.
fn verifier(config: PylorosConfig) -> PylorosAuth {
    PylorosAuth::new(config)
        .unwrap()
        .with_min_jwks_refresh_interval(Duration::ZERO)
}

async fn setup() -> (FakeIssuer, Signer, PylorosAuth) {
    let issuer = FakeIssuer::start().await;
    let key = Signer::new("k1", 0);
    issuer.publish(&[&key]);
    let auth = verifier(config(&issuer));
    (issuer, key, auth)
}

async fn rejection(auth: &PylorosAuth, token: &str) -> ErrorCode {
    auth.verify(token).await.unwrap_err().code()
}

/// Waits up to five seconds for `condition` (background work such as a JWKS refresh).
async fn eventually(condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(Instant::now() < deadline, "condition not met in time");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn a_valid_token_yields_the_mapped_identity() {
    let (issuer, key, auth) = setup().await;
    let token = key.sign(&issuer.claims("alice", "org-a", "member"));
    let id = auth.verify(&token).await.unwrap();
    assert_eq!(id.subject, SubjectId::new("alice"));
    assert_eq!(id.primary_org, Some(OrgId::new("org-a")));
    assert_eq!(id.orgs, [OrgId::new("org-a")].into());
    assert_eq!(id.scopes, [Scope::Read, Scope::Write].into());
    assert_eq!(
        id.org_grants[&OrgId::new("org-a")].roles,
        [Role::Member].into()
    );
    assert!(id.role_claims_present);
}

#[tokio::test]
async fn an_audience_array_containing_ours_is_accepted() {
    let (issuer, key, auth) = setup().await;
    let mut claims = issuer.claims("alice", "org-a", "member");
    claims["aud"] = json!(["other", AUDIENCE]);
    auth.verify(&key.sign(&claims)).await.unwrap();
}

#[tokio::test]
async fn expired_tokens_are_rejected_beyond_the_clock_skew() {
    let (issuer, key, auth) = setup().await;
    let mut claims = issuer.claims("alice", "org-a", "member");
    claims["exp"] = json!(now() - 10);
    auth.verify(&key.sign(&claims))
        .await
        .expect("within the 30 s skew");
    claims["exp"] = json!(now() - 120);
    let code = rejection(&auth, &key.sign(&claims)).await;
    assert_eq!(code, ErrorCode::Unauthenticated);
}

#[tokio::test]
async fn tokens_not_yet_valid_are_rejected() {
    let (issuer, key, auth) = setup().await;
    let mut claims = issuer.claims("alice", "org-a", "member");
    claims["nbf"] = json!(now() + 600);
    let code = rejection(&auth, &key.sign(&claims)).await;
    assert_eq!(code, ErrorCode::Unauthenticated);
}

#[tokio::test]
async fn wrong_audience_issuer_or_missing_claims_are_rejected() {
    let (issuer, key, auth) = setup().await;
    let base = issuer.claims("alice", "org-a", "member");
    let cases: [(&str, Value); 4] = [
        ("aud", json!("rustdrive-mcp")),
        ("iss", json!("https://evil.example")),
        ("exp", Value::Null),
        ("sub", Value::Null),
    ];
    for (claim, value) in cases {
        let mut claims = base.clone();
        if value.is_null() {
            claims.as_object_mut().unwrap().remove(claim);
        } else {
            claims[claim] = value;
        }
        let code = rejection(&auth, &key.sign(&claims)).await;
        assert_eq!(code, ErrorCode::Unauthenticated, "{claim}");
    }
}

#[tokio::test]
async fn a_bad_signature_is_rejected() {
    let (issuer, _key, auth) = setup().await;
    let forger = Signer::new("forger", 2);
    // Signed by another key but naming the published key ID.
    let token = forger.sign_as("k1", &issuer.claims("alice", "org-a", "admin"));
    assert_eq!(rejection(&auth, &token).await, ErrorCode::Unauthenticated);

    // A tampered payload under a genuine signature.
    let key = Signer::new("k1", 0);
    issuer.publish(&[&key]);
    let auth = verifier(config(&issuer));
    let genuine = key.sign(&issuer.claims("alice", "org-a", "member"));
    let admin = key.sign(&issuer.claims("alice", "org-a", "admin"));
    let mut parts: Vec<&str> = genuine.split('.').collect();
    parts[1] = admin.split('.').nth(1).unwrap();
    let tampered = parts.join(".");
    auth.verify(&genuine).await.unwrap();
    assert_eq!(
        rejection(&auth, &tampered).await,
        ErrorCode::Unauthenticated
    );
}

#[tokio::test]
async fn symmetric_and_none_algorithms_are_rejected() {
    let (issuer, _key, auth) = setup().await;
    let claims = issuer.claims("alice", "org-a", "admin");
    for alg in ["HS256", "none"] {
        let header = json!({"alg": alg, "typ": "JWT", "kid": "k1"});
        let token = unsigned_token(&header, &claims, b"whatever");
        assert_eq!(
            rejection(&auth, &token).await,
            ErrorCode::Unauthenticated,
            "{alg}"
        );
    }
}

#[tokio::test]
async fn a_rotated_key_is_fetched_once_and_then_cached() {
    let (issuer, old, auth) = setup().await;
    auth.verify(&old.sign(&issuer.claims("alice", "org-a", "member")))
        .await
        .unwrap();
    assert_eq!(issuer.jwks_fetches(), 1);

    let new = Signer::new("k2", 1);
    issuer.publish(&[&old, &new]);
    let token = new.sign(&issuer.claims("alice", "org-a", "member"));
    auth.verify(&token).await.unwrap();
    assert_eq!(issuer.jwks_fetches(), 2, "unknown kid refreshes the set");
    auth.verify(&token).await.unwrap();
    auth.verify(&old.sign(&issuer.claims("bob", "org-a", "member")))
        .await
        .unwrap();
    assert_eq!(issuer.jwks_fetches(), 2, "both keys are now cached");
}

#[tokio::test]
async fn a_key_id_unknown_after_refresh_is_rejected() {
    let (issuer, _key, auth) = setup().await;
    let stranger = Signer::new("k9", 1);
    let token = stranger.sign(&issuer.claims("alice", "org-a", "member"));
    assert_eq!(rejection(&auth, &token).await, ErrorCode::Unauthenticated);
    assert_eq!(issuer.jwks_fetches(), 1);
}

#[tokio::test]
async fn unknown_key_id_refreshes_are_throttled() {
    let issuer = FakeIssuer::start().await;
    let key = Signer::new("k1", 0);
    issuer.publish(&[&key]);
    let auth = PylorosAuth::new(config(&issuer)).unwrap();
    auth.verify(&key.sign(&issuer.claims("alice", "org-a", "member")))
        .await
        .unwrap();
    for kid in ["x1", "x2", "x3"] {
        let token = Signer::new(kid, 1).sign(&issuer.claims("alice", "org-a", "member"));
        // The key may have just been rotated in: retry, rather than log in again.
        let err = auth.verify(&token).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Unavailable, "{kid}");
        let wait = err.retry_after().unwrap();
        assert!(wait > Duration::ZERO && wait <= Duration::from_secs(10));
    }
    assert_eq!(
        issuer.jwks_fetches(),
        1,
        "forged key IDs do not hit the issuer"
    );
}

#[tokio::test]
async fn cached_keys_keep_working_when_the_jwks_endpoint_fails() {
    let issuer = FakeIssuer::start().await;
    let key = Signer::new("k1", 0);
    issuer.publish(&[&key]);
    let mut cfg = config(&issuer);
    cfg.jwks_cache = Duration::ZERO;
    let auth = verifier(cfg);
    let token = key.sign(&issuer.claims("alice", "org-a", "member"));
    auth.verify(&token).await.unwrap();
    issuer.break_jwks(true);
    auth.verify(&token).await.unwrap();
    eventually(|| issuer.jwks_fetches() >= 2).await; // the expired cache is refreshed
    auth.verify(&token).await.unwrap();
}

/// Regression: the cache lock was held across the JWKS fetch, so a black-holed issuer
/// stalled every request, including those whose key was cached.
#[tokio::test]
async fn cached_keys_are_served_at_once_while_the_jwks_endpoint_hangs() {
    let issuer = FakeIssuer::start().await;
    let key = Signer::new("k1", 0);
    issuer.publish(&[&key]);
    let mut cfg = config(&issuer);
    cfg.jwks_cache = Duration::ZERO;
    cfg.http_timeout = Duration::from_secs(3);
    let auth = verifier(cfg);
    let token = key.sign(&issuer.claims("alice", "org-a", "member"));
    auth.verify(&token).await.unwrap();

    issuer.stall_jwks(Duration::from_secs(30));
    let started = Instant::now();
    for _ in 0..5 {
        auth.verify(&token).await.unwrap();
    }
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "verification waited for the JWKS fetch: {:?}",
        started.elapsed()
    );
    eventually(|| issuer.jwks_fetches() == 2).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(issuer.jwks_fetches(), 2, "one refresh at a time");
}

#[tokio::test]
async fn a_moved_jwks_is_found_once_discovery_is_refetched() {
    let (issuer, old, auth) = setup().await;
    auth.verify(&old.sign(&issuer.claims("alice", "org-a", "member")))
        .await
        .unwrap();
    let new = Signer::new("k2", 1);
    issuer.publish(&[&old, &new]);
    issuer.move_jwks();
    let token = new.sign(&issuer.claims("alice", "org-a", "member"));
    // The cached discovery document still names the old path, which now fails ...
    assert_eq!(rejection(&auth, &token).await, ErrorCode::Unavailable);
    // ... so the next refresh refetches discovery and finds the new path.
    auth.verify(&token).await.unwrap();
    assert_eq!(issuer.discovery_fetches(), 2);
}

#[tokio::test]
async fn a_failed_discovery_fetch_is_not_retried_on_every_request() {
    let issuer = FakeIssuer::start().await;
    issuer.break_discovery(true);
    let auth = verifier(config(&issuer));
    for sub in ["a", "b", "c", "d", "e"] {
        let token = Signer::new(sub, 0).sign(&issuer.claims(sub, "org-a", "member"));
        assert_eq!(rejection(&auth, &token).await, ErrorCode::Unavailable);
    }
    assert_eq!(issuer.discovery_fetches(), 1);
    assert_eq!(issuer.jwks_fetches(), 0);
}

#[tokio::test]
async fn garbage_opaque_tokens_during_an_outage_cost_one_issuer_request() {
    let issuer = FakeIssuer::start().await;
    issuer.break_discovery(true);
    let auth = verifier(with_introspection(config(&issuer)));
    for i in 0..10 {
        let err = auth.verify(&format!("garbage-{i}")).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Unavailable);
        assert!(err.retry_after().is_some());
    }
    assert_eq!(issuer.discovery_fetches(), 1);
    assert_eq!(issuer.introspections(), 0);
}

#[tokio::test]
async fn introspection_is_paused_after_a_failed_request() {
    let issuer = FakeIssuer::start().await;
    let mut cfg = config(&issuer);
    cfg.introspection = Some(IntrospectionCredentials {
        client_id: INTROSPECTION_ID.into(),
        client_secret: "wrong".into(),
    });
    let auth = verifier(cfg);
    for i in 0..5 {
        let err = auth.verify(&format!("opaque-{i}")).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Unavailable);
    }
    assert_eq!(issuer.introspections(), 1);
}

#[tokio::test]
async fn without_keys_or_introspection_an_unreachable_issuer_is_unavailable() {
    let issuer = FakeIssuer::start().await;
    issuer.break_jwks(true);
    let auth = verifier(config(&issuer));
    let token = Signer::new("k1", 0).sign(&issuer.claims("alice", "org-a", "member"));
    let err = auth.verify(&token).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
    assert!(err.retry_after().is_some());
}

#[tokio::test]
async fn introspection_covers_an_unreachable_jwks() {
    let issuer = FakeIssuer::start().await;
    issuer.break_jwks(true);
    let auth = verifier(with_introspection(config(&issuer)));
    let key = Signer::new("k1", 0);
    let claims = issuer.claims("alice", "org-a", "member");
    let token = key.sign(&claims);
    issuer.activate(&token, claims);
    let id = auth.verify(&token).await.unwrap();
    assert_eq!(id.subject, SubjectId::new("alice"));
    assert_eq!(issuer.introspections(), 1);

    let inactive = key.sign(&issuer.claims("bob", "org-a", "member"));
    assert_eq!(
        rejection(&auth, &inactive).await,
        ErrorCode::Unauthenticated
    );
}

#[tokio::test]
async fn opaque_tokens_are_introspected_when_configured() {
    let (issuer, _key, auth) = setup().await;
    assert_eq!(
        rejection(&auth, "opaque-token").await,
        ErrorCode::Unauthenticated
    );

    let auth = verifier(with_introspection(config(&issuer)));
    issuer.activate("opaque-token", issuer.claims("alice", "org-a", "guest"));
    let id = auth.verify("opaque-token").await.unwrap();
    assert_eq!(
        id.org_grants[&OrgId::new("org-a")].roles,
        [Role::Guest].into()
    );
    assert_eq!(
        rejection(&auth, "other-opaque").await,
        ErrorCode::Unauthenticated
    );
}

#[tokio::test]
async fn introspected_tokens_for_another_audience_or_issuer_are_rejected() {
    let issuer = FakeIssuer::start().await;
    let auth = verifier(with_introspection(config(&issuer)));
    let mut foreign_aud = issuer.claims("alice", "org-a", "member");
    foreign_aud["aud"] = json!("rustdrive-mcp");
    issuer.activate("t-aud", foreign_aud);
    let mut foreign_iss = issuer.claims("alice", "org-a", "member");
    foreign_iss["iss"] = json!("https://evil.example");
    issuer.activate("t-iss", foreign_iss);
    for token in ["t-aud", "t-iss"] {
        assert_eq!(
            rejection(&auth, token).await,
            ErrorCode::Unauthenticated,
            "{token}"
        );
    }
}

#[tokio::test]
async fn wrong_introspection_credentials_make_introspection_unavailable() {
    let issuer = FakeIssuer::start().await;
    let mut cfg = config(&issuer);
    cfg.introspection = Some(IntrospectionCredentials {
        client_id: INTROSPECTION_ID.into(),
        client_secret: "wrong".into(),
    });
    let auth = verifier(cfg);
    let err = auth.verify("opaque-token").await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
}

#[tokio::test]
async fn absent_role_claims_are_reported_not_treated_as_no_roles() {
    let (issuer, key, auth) = setup().await;
    let mut claims = issuer.claims("alice", "org-a", "member");
    for claim in ["roles", "permissions", "org_roles", "org_permissions"] {
        claims.as_object_mut().unwrap().remove(claim);
    }
    let id = auth.verify(&key.sign(&claims)).await.unwrap();
    assert!(!id.role_claims_present);
}

#[tokio::test]
async fn roles_of_other_clients_are_ignored() {
    let (issuer, key, auth) = setup().await;
    let mut claims = issuer.claims("alice", "org-a", "member");
    claims["org_roles"] = json!({"org-a": ["cyb_other:admin"]});
    let id = auth.verify(&key.sign(&claims)).await.unwrap();
    assert!(id.org_grants[&OrgId::new("org-a")].roles.is_empty());
}
