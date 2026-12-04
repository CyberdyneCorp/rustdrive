//! Runs the `BlobStore` conformance suite against the backend named by
//! `RUSTDRIVE_CONFORMANCE_ENDPOINT` (RustFS or MinIO in CI). See `docs/blob-store.md`.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod common;

rustdrive_blob_conformance::conformance_tests!(common::store_from_env());

#[tokio::test]
async fn wrong_credentials_are_a_permission_error() {
    use rustdrive_application::{BlobError, BlobStore, HealthProbe};
    let Some(mut settings) = rustdrive_blob_conformance::require_store(common::settings_from_env())
    else {
        return;
    };
    settings.secret_access_key = "definitely-wrong".into();
    let store = rustdrive_rustfs::S3BlobStore::new(&settings).expect("settings");
    match store.head("any-key").await {
        Err(BlobError::Permission(_)) => {}
        other => panic!("expected a permission error, got {other:?}"),
    }
    assert!(store.check().await.is_err(), "readiness probe must fail");
}
