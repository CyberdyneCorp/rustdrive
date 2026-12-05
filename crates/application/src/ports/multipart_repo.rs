//! S3 multipart uploads and their staged parts (`s3_multipart_uploads`, `s3_multipart_parts`).
//! Reached through [`crate::uow::Tx::s3_multipart`] (design D-4a.2, decision C9 of D-4a.6).
//!
//! Parts arrive in any order, on any node, and can be resent: each is encrypted on arrival
//! under the upload's random DEK and staged as its own object, recorded here. Completion
//! streams them in part order through an internal resumable session.

use async_trait::async_trait;
use rustdrive_domain::{MultipartId, NodeId, SubjectId, TenantId, Timestamp};
use serde_json::{Map, Value};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};

/// An S3 multipart upload in progress.
#[derive(Clone, PartialEq, Eq)]
pub struct MultipartUpload {
    pub tenant: TenantId,
    pub id: MultipartId,
    /// The bucket's root folder; `key` is below it.
    pub root: NodeId,
    pub key: String,
    /// The upload's random DEK, wrapped by the tenant KEK `kek_version`.
    pub dek_wrapped: Vec<u8>,
    pub kek_version: u32,
    pub mime_type: Option<String>,
    /// `x-amz-meta-*` and tagging sent at creation, applied at completion.
    pub metadata: Map<String, Value>,
    pub created_by: SubjectId,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
}

impl std::fmt::Debug for MultipartUpload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MultipartUpload")
            .field("tenant", &self.tenant)
            .field("id", &self.id)
            .field("root", &self.root)
            .field("kek_version", &self.kek_version)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// One staged part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultipartPart {
    pub tenant: TenantId,
    pub upload: MultipartId,
    /// 1 to 10000.
    pub number: u16,
    /// Plaintext size.
    pub size: u64,
    pub etag: String,
    /// The staged ciphertext object.
    pub staging_key: String,
    pub created_at: Timestamp,
}

#[async_trait]
pub trait MultipartRepo: Send {
    async fn create(&mut self, upload: &MultipartUpload) -> Result<(), AppError>;

    async fn get(
        &mut self,
        tenant: TenantId,
        id: MultipartId,
    ) -> Result<Option<MultipartUpload>, AppError>;

    /// The uploads in progress below bucket root `root`, by key then creation.
    async fn list(
        &mut self,
        tenant: TenantId,
        root: NodeId,
        page: &PageRequest,
    ) -> Result<Page<MultipartUpload>, AppError>;

    /// Records a part; a resent part replaces the earlier one, which is returned so its staged
    /// object can be deleted.
    async fn put_part(&mut self, part: &MultipartPart) -> Result<Option<MultipartPart>, AppError>;

    /// The upload's parts by part number.
    async fn parts(
        &mut self,
        tenant: TenantId,
        upload: MultipartId,
    ) -> Result<Vec<MultipartPart>, AppError>;

    /// Deletes the upload and its part rows; returns whether it existed. The caller deletes
    /// the staged objects.
    async fn delete(&mut self, tenant: TenantId, id: MultipartId) -> Result<bool, AppError>;

    /// Up to `limit` uploads that expired before `before`, in every tenant (the expiry
    /// sweep's work list).
    async fn expired(
        &mut self,
        before: Timestamp,
        limit: u32,
    ) -> Result<Vec<MultipartUpload>, AppError>;
}
