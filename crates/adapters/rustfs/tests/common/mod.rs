//! Builds the store under test from `RUSTDRIVE_CONFORMANCE_*` environment variables.

use rustdrive_application::BlobStore;
use rustdrive_rustfs::{S3BlobStore, S3Settings};

/// `None` when `RUSTDRIVE_CONFORMANCE_ENDPOINT` is unset (suite skipped unless required).
pub async fn store_from_env() -> Option<Box<dyn BlobStore>> {
    let s3 = s3_from_env().await?;
    Some(Box::new(s3))
}

pub async fn s3_from_env() -> Option<S3BlobStore> {
    let store = S3BlobStore::new(&settings_from_env()?).expect("valid conformance settings");
    store
        .ensure_bucket()
        .await
        .expect("create conformance bucket");
    Some(store)
}

/// The backend's settings, or `None` when `RUSTDRIVE_CONFORMANCE_ENDPOINT` is unset.
pub fn settings_from_env() -> Option<S3Settings> {
    let endpoint = std::env::var("RUSTDRIVE_CONFORMANCE_ENDPOINT").ok()?;
    let var = |name: &str, default: &str| {
        std::env::var(format!("RUSTDRIVE_CONFORMANCE_{name}")).unwrap_or_else(|_| default.into())
    };
    Some(S3Settings {
        allow_http: endpoint.starts_with("http://"),
        endpoint,
        region: var("REGION", "us-east-1"),
        bucket: var("BUCKET", "rustdrive-conformance"),
        access_key_id: var("ACCESS_KEY", "rustdrive"),
        secret_access_key: var("SECRET_KEY", "rustdrive-dev-secret"),
        force_path_style: true,
    })
}
