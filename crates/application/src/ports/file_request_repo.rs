//! File requests and the uploads they received (`file_requests`, `file_request_uploads`).
//! Reached through [`crate::uow::Tx::file_requests`].

use async_trait::async_trait;
use rustdrive_domain::{
    FileRequest, FileRequestId, NodeId, RequestUpload, TenantId, Timestamp, TokenHash,
};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};

#[async_trait]
pub trait FileRequestRepo: Send {
    async fn insert(&mut self, request: &FileRequest) -> Result<(), AppError>;

    async fn get(
        &mut self,
        tenant: TenantId,
        id: FileRequestId,
    ) -> Result<Option<FileRequest>, AppError>;

    /// The request whose token hashes to `hash`, in any tenant, closed or not.
    async fn find_by_token(&mut self, hash: &TokenHash) -> Result<Option<FileRequest>, AppError>;

    /// The request, locked until the transaction ends (uploads update its totals).
    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: FileRequestId,
    ) -> Result<Option<FileRequest>, AppError>;

    /// The folder's requests, newest first.
    async fn list_for_folder(
        &mut self,
        tenant: TenantId,
        folder: NodeId,
        page: &PageRequest,
    ) -> Result<Page<FileRequest>, AppError>;

    /// Saves title, instructions, limits, sign-in requirement and expiry.
    async fn update(&mut self, request: &FileRequest) -> Result<(), AppError>;

    /// Closes the request at `at`; returns whether it was open.
    async fn close(
        &mut self,
        tenant: TenantId,
        id: FileRequestId,
        at: Timestamp,
    ) -> Result<bool, AppError>;

    /// Deletes the request and its upload records (the uploaded files stay); returns whether
    /// it existed.
    async fn delete(&mut self, tenant: TenantId, id: FileRequestId) -> Result<bool, AppError>;

    /// Records an accepted upload and adds it to the request's count and total size.
    async fn record_upload(&mut self, upload: &RequestUpload) -> Result<(), AppError>;
}
