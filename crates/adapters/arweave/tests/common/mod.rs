//! Shared by the integration tests: the test wallet and egress guards.
#![allow(dead_code, reason = "each test crate uses part of it")]
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;

use bytes::Bytes;
use rustdrive_application::ports::{EgressClient, EgressMethod, EgressRequest};
use rustdrive_arweave::wallet::Wallet;
use rustdrive_domain::EgressAllowlist;
use rustdrive_egress::{EgressGuard, EgressSettings};

pub const TEST_WALLET: &[u8] = include_bytes!("../../testdata/test-wallet.json");

pub fn wallet() -> Wallet {
    Wallet::from_jwk(TEST_WALLET).unwrap()
}

/// The guard with the development overrides on: arlocal and the stubs listen on loopback over
/// plain HTTP (decision C9; `ssrf.yml` keeps both off).
pub fn relaxed_egress() -> Arc<dyn EgressClient> {
    let settings = EgressSettings {
        allow_private_targets: true,
        allow_http: true,
        ..EgressSettings::default()
    };
    Arc::new(EgressGuard::new(settings).unwrap())
}

/// A plain GET outside the adapter (arlocal's `/mint` and `/mine`).
pub async fn get(egress: &dyn EgressClient, url: &str) -> (u16, Bytes) {
    let response = egress
        .send(EgressRequest {
            allowlist: EgressAllowlist::any(),
            method: EgressMethod::Get,
            url: url.to_owned(),
            headers: Vec::new(),
            body: Bytes::new(),
        })
        .await
        .unwrap();
    (response.status, response.body)
}

/// A tag value no other run uses.
pub fn unique(label: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{label}-{nanos}-{}", std::process::id())
}
