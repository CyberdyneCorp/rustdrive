//! `BlobStore` adapter over the S3 API, for RustFS and any S3-compatible store (decision D2).
//!
//! Only the S3 API is used, so the same adapter works against RustFS, MinIO or AWS S3. The
//! conformance suite in `rustdrive-blob-conformance` must pass against every backend in use.

use std::fmt::Write as _;

mod errors;
mod stream;

use async_trait::async_trait;
use aws_sdk_s3::Client;
use aws_sdk_s3::config::{
    BehaviorVersion, Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation,
};
use aws_sdk_s3::error::ProvideErrorMetadata;
use aws_sdk_s3::types::{CompletedMultipartUpload, CompletedPart as S3Part};
use rustdrive_application::{
    BlobError, BlobStore, ByteRange, ByteStream, CompletedPart, HealthProbe, ListPage, ObjectInfo,
    ProbeError, UploadId,
};

use errors::map_err;
use stream::{from_s3_body, to_s3_body};

/// Connection settings for an S3-compatible store.
#[derive(Clone)]
pub struct S3Settings {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    /// Path-style addressing (`endpoint/bucket/key`); RustFS and MinIO need it.
    pub force_path_style: bool,
    /// Allow a plain `http://` endpoint. Development only.
    pub allow_http: bool,
}

impl std::fmt::Debug for S3Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3Settings")
            .field("endpoint", &self.endpoint)
            .field("region", &self.region)
            .field("bucket", &self.bucket)
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"[redacted]")
            .field("force_path_style", &self.force_path_style)
            .field("allow_http", &self.allow_http)
            .finish()
    }
}

/// Why the adapter refused its settings.
#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("blob.endpoint uses plain http; set blob.allow_http = true for development only")]
    PlainHttp,
    #[error("blob.endpoint must start with https:// (or http:// with blob.allow_http)")]
    BadScheme,
}

/// S3-API blob store.
#[derive(Debug, Clone)]
pub struct S3BlobStore {
    client: Client,
    bucket: String,
}

impl S3BlobStore {
    /// Builds the client. Refuses plain HTTP unless `allow_http` is set.
    pub fn new(settings: &S3Settings) -> Result<Self, SettingsError> {
        let endpoint = settings.endpoint.as_str();
        if endpoint.starts_with("http://") {
            if !settings.allow_http {
                return Err(SettingsError::PlainHttp);
            }
        } else if !endpoint.starts_with("https://") {
            return Err(SettingsError::BadScheme);
        }
        let credentials = Credentials::new(
            &settings.access_key_id,
            &settings.secret_access_key,
            None,
            None,
            "rustdrive-config",
        );
        let config = aws_sdk_s3::Config::builder()
            .behavior_version(BehaviorVersion::latest())
            .endpoint_url(endpoint)
            .region(Region::new(settings.region.clone()))
            .credentials_provider(credentials)
            .force_path_style(settings.force_path_style)
            // Checksums only where S3 requires them: keeps the wire format plain for every
            // S3-compatible backend. Integrity of content is enforced by AEAD from phase 1.
            .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
            .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
            .build();
        Ok(Self {
            client: Client::from_conf(config),
            bucket: settings.bucket.clone(),
        })
    }

    /// Creates the bucket if it does not exist. Used by setup tooling and tests, not by use cases.
    pub async fn ensure_bucket(&self) -> Result<(), BlobError> {
        match self.client.head_bucket().bucket(&self.bucket).send().await {
            Ok(_) => Ok(()),
            Err(err) => match map_err(err) {
                BlobError::NotFound => {
                    match self
                        .client
                        .create_bucket()
                        .bucket(&self.bucket)
                        .send()
                        .await
                    {
                        Ok(_) => Ok(()),
                        // Another caller created it between our head and create.
                        Err(e) if errors::is_already_owned(e.code()) => Ok(()),
                        Err(e) => Err(map_err(e)),
                    }
                }
                other => Err(other),
            },
        }
    }

    fn copy_source(&self, key: &str) -> String {
        format!("{}/{}", self.bucket, encode_key(key))
    }
}

/// Percent-encodes a key for `x-amz-copy-source`, keeping `/` and unreserved characters.
fn encode_key(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    for b in key.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn to_i64(len: u64) -> Result<i64, BlobError> {
    i64::try_from(len).map_err(|_| BlobError::InvalidRequest("length exceeds i64".into()))
}

#[async_trait]
impl BlobStore for S3BlobStore {
    async fn put(&self, key: &str, body: ByteStream, len: u64) -> Result<(), BlobError> {
        self.client
            .put_object()
            .bucket(&self.bucket)
            .key(key)
            .content_length(to_i64(len)?)
            .body(to_s3_body(body))
            .send()
            .await
            .map_err(map_err)?;
        Ok(())
    }

    async fn get(&self, key: &str) -> Result<ByteStream, BlobError> {
        let out = self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(key)
            .send()
            .await
            .map_err(map_err)?;
        Ok(from_s3_body(out.body))
    }

    async fn get_range(&self, key: &str, range: ByteRange) -> Result<ByteStream, BlobError> {
        let out = self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(key)
            .range(format!("bytes={}-{}", range.start, range.end_inclusive))
            .send()
            .await
            .map_err(map_err)?;
        Ok(from_s3_body(out.body))
    }

    async fn head(&self, key: &str) -> Result<ObjectInfo, BlobError> {
        let out = self
            .client
            .head_object()
            .bucket(&self.bucket)
            .key(key)
            .send()
            .await
            .map_err(map_err)?;
        let size = out
            .content_length()
            .and_then(|n| u64::try_from(n).ok())
            .unwrap_or(0);
        Ok(ObjectInfo {
            key: key.to_owned(),
            size,
        })
    }

    async fn delete(&self, key: &str) -> Result<(), BlobError> {
        self.client
            .delete_object()
            .bucket(&self.bucket)
            .key(key)
            .send()
            .await
            .map_err(map_err)?;
        Ok(())
    }

    async fn list_prefix(
        &self,
        prefix: &str,
        next: Option<String>,
        limit: u16,
    ) -> Result<ListPage, BlobError> {
        let out = self
            .client
            .list_objects_v2()
            .bucket(&self.bucket)
            .prefix(prefix)
            .max_keys(i32::from(limit.max(1)))
            .set_continuation_token(next)
            .send()
            .await
            .map_err(map_err)?;
        let objects = out
            .contents()
            .iter()
            .filter_map(|o| {
                Some(ObjectInfo {
                    key: o.key()?.to_owned(),
                    size: o.size().and_then(|n| u64::try_from(n).ok()).unwrap_or(0),
                })
            })
            .collect();
        let more = out.is_truncated().unwrap_or(false);
        let next = if more {
            out.next_continuation_token().map(str::to_owned)
        } else {
            None
        };
        Ok(ListPage { objects, next })
    }

    async fn copy(&self, from: &str, to: &str) -> Result<(), BlobError> {
        self.client
            .copy_object()
            .bucket(&self.bucket)
            .key(to)
            .copy_source(self.copy_source(from))
            .send()
            .await
            .map_err(map_err)?;
        Ok(())
    }

    async fn create_multipart(&self, key: &str) -> Result<UploadId, BlobError> {
        let out = self
            .client
            .create_multipart_upload()
            .bucket(&self.bucket)
            .key(key)
            .send()
            .await
            .map_err(map_err)?;
        out.upload_id()
            .map(|id| UploadId(id.to_owned()))
            .ok_or_else(|| BlobError::Transport("store returned no upload ID".into()))
    }

    async fn upload_part(
        &self,
        key: &str,
        upload: &UploadId,
        number: u16,
        body: ByteStream,
        len: u64,
    ) -> Result<CompletedPart, BlobError> {
        if number == 0 {
            return Err(BlobError::InvalidRequest("part numbers start at 1".into()));
        }
        let out = self
            .client
            .upload_part()
            .bucket(&self.bucket)
            .key(key)
            .upload_id(&upload.0)
            .part_number(i32::from(number))
            .content_length(to_i64(len)?)
            .body(to_s3_body(body))
            .send()
            .await
            .map_err(map_err)?;
        let etag = out
            .e_tag()
            .ok_or_else(|| BlobError::Transport("store returned no part ETag".into()))?;
        Ok(CompletedPart {
            number,
            etag: etag.to_owned(),
        })
    }

    async fn complete_multipart(
        &self,
        key: &str,
        upload: &UploadId,
        parts: Vec<CompletedPart>,
    ) -> Result<(), BlobError> {
        let parts = parts
            .into_iter()
            .map(|p| {
                S3Part::builder()
                    .part_number(i32::from(p.number))
                    .e_tag(p.etag)
                    .build()
            })
            .collect();
        self.client
            .complete_multipart_upload()
            .bucket(&self.bucket)
            .key(key)
            .upload_id(&upload.0)
            .multipart_upload(
                CompletedMultipartUpload::builder()
                    .set_parts(Some(parts))
                    .build(),
            )
            .send()
            .await
            .map_err(map_err)?;
        Ok(())
    }

    async fn abort_multipart(&self, key: &str, upload: &UploadId) -> Result<(), BlobError> {
        self.client
            .abort_multipart_upload()
            .bucket(&self.bucket)
            .key(key)
            .upload_id(&upload.0)
            .send()
            .await
            .map_err(map_err)?;
        Ok(())
    }
}

/// Readiness probe: the bucket must exist and accept the configured credentials.
#[async_trait]
impl HealthProbe for S3BlobStore {
    fn name(&self) -> &'static str {
        "blob_store"
    }

    async fn check(&self) -> Result<(), ProbeError> {
        self.client
            .head_bucket()
            .bucket(&self.bucket)
            .send()
            .await
            .map(|_| ())
            .map_err(|e| ProbeError(map_err(e).to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(endpoint: &str, allow_http: bool) -> S3Settings {
        S3Settings {
            endpoint: endpoint.into(),
            region: "us-east-1".into(),
            bucket: "b".into(),
            access_key_id: "k".into(),
            secret_access_key: "very-secret".into(),
            force_path_style: true,
            allow_http,
        }
    }

    #[test]
    fn plain_http_is_refused_without_the_flag() {
        assert!(matches!(
            S3BlobStore::new(&settings("http://localhost:9000", false)),
            Err(SettingsError::PlainHttp)
        ));
        assert!(S3BlobStore::new(&settings("http://localhost:9000", true)).is_ok());
        assert!(S3BlobStore::new(&settings("https://s3.example", false)).is_ok());
        assert!(matches!(
            S3BlobStore::new(&settings("ftp://x", true)),
            Err(SettingsError::BadScheme)
        ));
    }

    #[test]
    fn debug_output_redacts_the_secret() {
        let text = format!("{:?}", settings("https://s3.example", false));
        assert!(!text.contains("very-secret"));
    }

    #[test]
    fn copy_source_is_percent_encoded() {
        assert_eq!(encode_key("a b/c+d"), "a%20b/c%2Bd");
    }
}
