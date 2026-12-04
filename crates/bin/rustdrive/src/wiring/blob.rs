//! The S3 blob store (RustFS, or another S3-compatible store).

use rustdrive_rustfs::{S3BlobStore, S3Settings};
use secrecy::ExposeSecret;

use crate::config::Config;

pub fn blob_store(config: &Config) -> anyhow::Result<S3BlobStore> {
    let blob = &config.blob;
    let settings = S3Settings {
        endpoint: blob.endpoint.clone().unwrap_or_default(),
        region: blob.region.clone(),
        bucket: blob.bucket.clone(),
        access_key_id: blob.access_key_id.clone().unwrap_or_default(),
        secret_access_key: blob
            .secret_access_key
            .as_ref()
            .map(|s| s.expose_secret().to_owned())
            .unwrap_or_default(),
        force_path_style: blob.force_path_style,
        allow_http: blob.allow_http,
    };
    Ok(S3BlobStore::new(&settings)?)
}
