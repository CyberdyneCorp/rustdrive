//! The shared KMS adapter suite, run against every backend.
//!
//! `local-file` always runs. `vault-transit` runs when `RUSTDRIVE_TEST_VAULT_ADDR` and
//! `RUSTDRIVE_TEST_VAULT_TOKEN` point at a Vault whose token may mount engines and create keys
//! (the compose dev Vault: `http://127.0.0.1:28200`, token `rustdrive-dev-root`); it is skipped
//! otherwise. The suite mounts its own transit engine and creates its keys idempotently.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::time::Duration;

use rustdrive_application::ErrorCode;
use rustdrive_application::ports::Kms;
use rustdrive_application::ports::kms::{KeyMaterial, KmsKeyId};
use rustdrive_kms::{LocalFileKms, VaultSettings, VaultTransitKms, verify_ed25519};
use secrecy::SecretString;
use serde_json::json;

struct Keys {
    wrap: KmsKeyId,
    other_wrap: KmsKeyId,
    sign: KmsKeyId,
    other_sign: KmsKeyId,
}

fn id(name: &str) -> KmsKeyId {
    KmsKeyId(name.to_owned())
}

async fn run_suite(kms: &dyn Kms, keys: &Keys) {
    wrap_round_trips(kms, keys).await;
    unwrap_detects_tampering_and_the_wrong_key(kms, keys).await;
    random_is_fresh(kms).await;
    signatures_verify_offline(kms, keys).await;
}

/// Shortest secret whose appearance in a ciphertext is evidence of a leak, not chance.
const MIN_LEAK_CHECK_LEN: usize = 16;

async fn wrap_round_trips(kms: &dyn Kms, keys: &Keys) {
    for len in [1u8, 32, 64] {
        let secret = KeyMaterial::new((0..len).map(|i| i ^ 0xA5).collect());
        let wrapped = kms.wrap(&keys.wrap, &secret).await.unwrap();
        // A short secret shows up in random ciphertext by chance (one byte in ~40 bytes: ~15%),
        // so only check lengths that cannot occur by accident.
        if secret.expose().len() >= MIN_LEAK_CHECK_LEN {
            assert!(
                !contains(&wrapped, secret.expose()),
                "wrapped bytes leak the key"
            );
        }
        let again = kms.wrap(&keys.wrap, &secret).await.unwrap();
        assert_ne!(wrapped, again, "wrapping must be randomized");
        let unwrapped = kms.unwrap(&keys.wrap, &wrapped).await.unwrap();
        assert_eq!(unwrapped, secret);
    }
}

async fn unwrap_detects_tampering_and_the_wrong_key(kms: &dyn Kms, keys: &Keys) {
    let secret = KeyMaterial::new(vec![0x42; 32]);
    let wrapped = kms.wrap(&keys.wrap, &secret).await.unwrap();

    let mut flipped = wrapped.clone();
    let middle = flipped.len() / 2;
    flipped[middle] ^= 0x01;
    let truncated = &wrapped[..wrapped.len() - 4];
    for bad in [&flipped[..], truncated, &[]] {
        let err = kms.unwrap(&keys.wrap, bad).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Integrity, "{err}");
    }
    let err = kms.unwrap(&keys.other_wrap, &wrapped).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Integrity, "{err}");
}

async fn random_is_fresh(kms: &dyn Kms) {
    let a = kms.random(32).await.unwrap();
    let b = kms.random(32).await.unwrap();
    assert_eq!(a.expose().len(), 32);
    assert_eq!(kms.random(48).await.unwrap().expose().len(), 48);
    assert_ne!(a, b);
}

async fn signatures_verify_offline(kms: &dyn Kms, keys: &Keys) {
    let message = b"checkpoint tenant=1 seq=42 head=abcd";
    let signature = kms.sign(&keys.sign, message).await.unwrap();
    assert_eq!(signature.len(), 64);
    let public = kms.public_key(&keys.sign).await.unwrap();
    assert_eq!(public.len(), 32);
    assert_eq!(kms.public_key(&keys.sign).await.unwrap(), public);

    assert!(verify_ed25519(&public, message, &signature));
    assert!(!verify_ed25519(
        &public,
        b"checkpoint tenant=1 seq=43",
        &signature
    ));
    let mut altered = signature.clone();
    altered[0] ^= 0x01;
    assert!(!verify_ed25519(&public, message, &altered));
    let other = kms.public_key(&keys.other_sign).await.unwrap();
    assert_ne!(other, public);
    assert!(!verify_ed25519(&other, message, &signature));
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[tokio::test]
async fn local_file_passes_the_suite() {
    let dir = tempfile::tempdir().unwrap();
    let kms = LocalFileKms::generate(&dir.path().join("master.key")).unwrap();
    let keys = Keys {
        wrap: id("rustdrive-master"),
        other_wrap: id("rustdrive-other"),
        sign: id("rustdrive-audit"),
        other_sign: id("rustdrive-audit-other"),
    };
    run_suite(&kms, &keys).await;
}

// ---- vault-transit ---------------------------------------------------------------------

const MOUNT: &str = "rustdrive-kms-test";

struct VaultEnv {
    addr: String,
    token: String,
}

fn vault_env() -> Option<VaultEnv> {
    let addr = std::env::var("RUSTDRIVE_TEST_VAULT_ADDR").ok()?;
    let token = std::env::var("RUSTDRIVE_TEST_VAULT_TOKEN").ok()?;
    Some(VaultEnv { addr, token })
}

impl VaultEnv {
    fn kms(&self) -> VaultTransitKms {
        VaultTransitKms::new(&VaultSettings {
            addr: self.addr.clone(),
            mount: MOUNT.into(),
            token: SecretString::from(self.token.clone()),
        })
        .unwrap()
    }

    async fn post(&self, path: &str, body: &serde_json::Value) -> reqwest::Response {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap()
            .post(format!("{}/v1/{path}", self.addr.trim_end_matches('/')))
            .header("X-Vault-Token", &self.token)
            .json(body)
            .send()
            .await
            .unwrap()
    }

    /// Mounts the transit engine unless it is already mounted.
    async fn ensure_mount(&self) {
        let response = self
            .post(
                &format!("sys/mounts/{MOUNT}"),
                &json!({ "type": "transit" }),
            )
            .await;
        if response.status().is_success() {
            return;
        }
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        assert!(
            body.contains("path is already in use"),
            "mounting transit failed: HTTP {status} {body}"
        );
    }

    /// Creates a transit key; Vault leaves an existing key of that name unchanged.
    async fn ensure_key(&self, name: &str, kind: &str) {
        let response = self
            .post(&format!("{MOUNT}/keys/{name}"), &json!({ "type": kind }))
            .await;
        assert!(
            response.status().is_success(),
            "creating key {name} failed: HTTP {}",
            response.status()
        );
    }

    async fn rotate(&self, name: &str) {
        let response = self
            .post(&format!("{MOUNT}/keys/{name}/rotate"), &json!({}))
            .await;
        assert!(response.status().is_success(), "rotating {name} failed");
    }
}

async fn provisioned_vault() -> Option<(VaultEnv, Keys)> {
    let Some(env) = vault_env() else {
        eprintln!("skipping: RUSTDRIVE_TEST_VAULT_ADDR / RUSTDRIVE_TEST_VAULT_TOKEN not set");
        return None;
    };
    env.ensure_mount().await;
    let keys = Keys {
        wrap: id("suite-wrap"),
        other_wrap: id("suite-wrap-other"),
        sign: id("suite-sign"),
        other_sign: id("suite-sign-other"),
    };
    for wrap in [&keys.wrap, &keys.other_wrap] {
        env.ensure_key(&wrap.0, "aes256-gcm96").await;
    }
    for sign in [&keys.sign, &keys.other_sign] {
        env.ensure_key(&sign.0, "ed25519").await;
    }
    Some((env, keys))
}

#[tokio::test]
async fn vault_transit_passes_the_suite() {
    let Some((env, keys)) = provisioned_vault().await else {
        return;
    };
    run_suite(&env.kms(), &keys).await;
}

#[tokio::test]
async fn vault_transit_unwraps_values_wrapped_before_a_key_rotation() {
    let Some((env, _)) = provisioned_vault().await else {
        return;
    };
    let key = id("suite-rotate");
    env.ensure_key(&key.0, "aes256-gcm96").await;
    let kms = env.kms();
    let secret = KeyMaterial::new(vec![7; 32]);
    let wrapped = kms.wrap(&key, &secret).await.unwrap();
    env.rotate(&key.0).await;
    assert_eq!(kms.unwrap(&key, &wrapped).await.unwrap(), secret);
    let rewrapped = kms.wrap(&key, &secret).await.unwrap();
    assert_ne!(
        rewrapped.split(|b| *b == b':').nth(1),
        wrapped.split(|b| *b == b':').nth(1),
        "new wraps use the rotated key version"
    );
}

#[tokio::test]
async fn vault_transit_signatures_survive_a_signing_key_rotation() {
    let Some((env, _)) = provisioned_vault().await else {
        return;
    };
    let key = id("suite-sign-rotate");
    env.ensure_key(&key.0, "ed25519").await;
    let kms = env.kms();
    let message = b"checkpoint tenant=1 seq=7";
    let before = kms.sign(&key, message).await.unwrap();
    let public = kms.public_key(&key).await.unwrap();
    env.rotate(&key.0).await;
    assert_eq!(kms.public_key(&key).await.unwrap(), public);
    assert!(verify_ed25519(&public, message, &before));
    let after = kms.sign(&key, message).await.unwrap();
    assert!(verify_ed25519(&public, message, &after));
}

#[tokio::test]
async fn vault_transit_reports_a_missing_key_as_internal_not_integrity() {
    let Some((env, keys)) = provisioned_vault().await else {
        return;
    };
    let kms = env.kms();
    let wrapped = kms
        .wrap(&keys.wrap, &KeyMaterial::new(vec![1; 32]))
        .await
        .unwrap();
    let err = kms
        .unwrap(&id("suite-key-that-does-not-exist"), &wrapped)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Internal, "{err}");
}

#[tokio::test]
async fn vault_transit_refuses_a_bad_token() {
    let Some(env) = vault_env() else {
        return;
    };
    let kms = VaultTransitKms::new(&VaultSettings {
        addr: env.addr.clone(),
        mount: MOUNT.into(),
        token: SecretString::from("not-a-real-token".to_owned()),
    })
    .unwrap();
    let err = kms.random(32).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Internal);
    assert!(!format!("{err:?}").contains("not-a-real-token"));
}
