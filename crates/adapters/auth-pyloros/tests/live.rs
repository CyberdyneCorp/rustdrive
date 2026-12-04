//! Verification against a running Pyloros. Skipped unless `RUSTDRIVE_TEST_PYLOROS_ISSUER`
//! names its issuer (the dev stack: `http://127.0.0.1:28000`).
//!
//! - `RUSTDRIVE_TEST_PYLOROS_AUDIENCE`: the API audience (default `rustdrive-api`).
//! - `RUSTDRIVE_TEST_PYLOROS_TOKEN` and `RUSTDRIVE_TEST_PYLOROS_ROLES_CLIENT_ID`: a real access
//!   token (`deploy/pyloros/login.sh member`) and the `rustdrive-service` client ID; when both
//!   are set, the token must verify and carry a product role.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod common;

use common::{Signer, now};
use rustdrive_application::ErrorCode;
use rustdrive_application::ports::AuthPort;
use rustdrive_auth_pyloros::{PylorosAuth, PylorosConfig};
use serde_json::{Value, json};

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn audience() -> String {
    env("RUSTDRIVE_TEST_PYLOROS_AUDIENCE").unwrap_or_else(|| "rustdrive-api".into())
}

#[tokio::test]
async fn a_forged_token_naming_a_live_key_is_rejected() {
    let Some(issuer) = env("RUSTDRIVE_TEST_PYLOROS_ISSUER") else {
        eprintln!("skipped: RUSTDRIVE_TEST_PYLOROS_ISSUER is not set");
        return;
    };
    let discovery: Value = reqwest::get(format!("{issuer}/.well-known/openid-configuration"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let jwks: Value = reqwest::get(discovery["jwks_uri"].as_str().unwrap())
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let kid = jwks["keys"][0]["kid"].as_str().unwrap();
    let claims = json!({
        "iss": issuer, "aud": audience(), "sub": "forged", "exp": now() + 60,
        "org": {"id": "o"}, "org_roles": {},
    });
    let token = Signer::new("unused", 0).sign_as(kid, &claims);
    let auth = PylorosAuth::new(PylorosConfig::new(&issuer, &audience(), "unused")).unwrap();
    let err = auth.verify(&token).await.unwrap_err();
    assert_eq!(
        err.code(),
        ErrorCode::Unauthenticated,
        "the live JWKS was fetched and the signature checked"
    );
}

#[tokio::test]
async fn a_real_token_verifies_with_its_roles() {
    let (Some(issuer), Some(token), Some(roles_client)) = (
        env("RUSTDRIVE_TEST_PYLOROS_ISSUER"),
        env("RUSTDRIVE_TEST_PYLOROS_TOKEN"),
        env("RUSTDRIVE_TEST_PYLOROS_ROLES_CLIENT_ID"),
    ) else {
        eprintln!("skipped: set RUSTDRIVE_TEST_PYLOROS_{{ISSUER,TOKEN,ROLES_CLIENT_ID}}");
        return;
    };
    let auth = PylorosAuth::new(PylorosConfig::new(&issuer, &audience(), &roles_client)).unwrap();
    let id = auth.verify(&token).await.unwrap();
    assert!(id.role_claims_present);
    let org = id
        .primary_org
        .clone()
        .expect("the token names an organization");
    assert!(
        !id.org_grants[&org].roles.is_empty(),
        "the roles client's role is mapped"
    );
}
