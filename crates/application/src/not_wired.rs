//! The phase-2 repositories of a [`crate::uow::Tx`] whose adapter has not landed yet.
//!
//! Phase 2 adds five transactional repositories, each implemented by a later work stream
//! (streams.md section 2). Until a stream implements its repository on `PgTx`, the `Tx`
//! accessor's default returns [`NotWired`], whose every method fails with 501
//! `not_implemented`. The fakes implement all five. Remove this file, and the accessors'
//! defaults, once every adapter has landed (phase-2 exit gate).

use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{
    FileRequest, FileRequestId, Grant, LinkId, NodeId, PermissionId, RelationshipBatch,
    RequestUpload, ShareLink, ShareRole, Subject, SubjectId, TenantId, Timestamp, TokenHash,
};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};
use crate::ports::{
    FileRequestRepo, OutboxClaim, OutboxEntry, OutboxId, PermissionRepo, RelationshipOutbox,
    ShareEntry, ShareIndex, ShareLinkRepo,
};

/// A repository without an adapter in this build.
#[derive(Debug)]
pub struct NotWired;

impl NotWired {
    /// A `&mut` to the zero-sized `NotWired`; leaking a zero-sized box allocates nothing.
    pub(crate) fn get() -> &'static mut NotWired {
        Box::leak(Box::new(NotWired))
    }
}

fn fail<T>() -> Result<T, AppError> {
    Err(AppError::not_implemented(
        "this repository has no adapter in this build",
    ))
}

#[async_trait]
impl RelationshipOutbox for NotWired {
    async fn enqueue(&mut self, _: &RelationshipBatch) -> Result<OutboxId, AppError> {
        fail()
    }
    async fn get(&mut self, _: TenantId, _: OutboxId) -> Result<Option<OutboxEntry>, AppError> {
        fail()
    }
    async fn claim(
        &mut self,
        _: TenantId,
        _: OutboxId,
        _: Duration,
    ) -> Result<Option<OutboxClaim>, AppError> {
        fail()
    }
    async fn claim_pending(
        &mut self,
        _: Duration,
        _: Duration,
        _: u32,
    ) -> Result<Vec<OutboxClaim>, AppError> {
        fail()
    }
    async fn mark_delivered(&mut self, _: &OutboxClaim) -> Result<bool, AppError> {
        fail()
    }
    async fn cancel(&mut self, _: &OutboxClaim) -> Result<bool, AppError> {
        fail()
    }
    async fn record_failure(
        &mut self,
        _: &OutboxClaim,
        _: &str,
        _: Duration,
    ) -> Result<bool, AppError> {
        fail()
    }
    async fn mark_failed(&mut self, _: &OutboxClaim, _: &str) -> Result<bool, AppError> {
        fail()
    }
    async fn release(&mut self, _: &OutboxClaim) -> Result<bool, AppError> {
        fail()
    }
    async fn prune(&mut self, _: Duration, _: u32) -> Result<u64, AppError> {
        fail()
    }
}

#[async_trait]
impl PermissionRepo for NotWired {
    async fn insert(&mut self, _: &Grant) -> Result<(), AppError> {
        fail()
    }
    async fn get(&mut self, _: TenantId, _: PermissionId) -> Result<Option<Grant>, AppError> {
        fail()
    }
    async fn find(
        &mut self,
        _: TenantId,
        _: NodeId,
        _: &Subject,
    ) -> Result<Option<Grant>, AppError> {
        fail()
    }
    async fn list_for_nodes(&mut self, _: TenantId, _: &[NodeId]) -> Result<Vec<Grant>, AppError> {
        fail()
    }
    async fn for_subject(&mut self, _: TenantId, _: &Subject) -> Result<Vec<Grant>, AppError> {
        fail()
    }
    async fn set_role(
        &mut self,
        _: TenantId,
        _: PermissionId,
        _: ShareRole,
    ) -> Result<bool, AppError> {
        fail()
    }
    async fn delete(&mut self, _: TenantId, _: PermissionId) -> Result<bool, AppError> {
        fail()
    }
    async fn owners_for_update(&mut self, _: TenantId, _: NodeId) -> Result<Vec<Grant>, AppError> {
        fail()
    }
}

#[async_trait]
impl ShareIndex for NotWired {
    async fn upsert(&mut self, _: &ShareEntry) -> Result<(), AppError> {
        fail()
    }
    async fn remove(&mut self, _: TenantId, _: &Subject, _: NodeId) -> Result<bool, AppError> {
        fail()
    }
    async fn list_for(
        &mut self,
        _: TenantId,
        _: &[Subject],
        _: &PageRequest,
    ) -> Result<Page<ShareEntry>, AppError> {
        fail()
    }
}

#[async_trait]
impl ShareLinkRepo for NotWired {
    async fn insert(&mut self, _: &ShareLink) -> Result<(), AppError> {
        fail()
    }
    async fn get(&mut self, _: TenantId, _: LinkId) -> Result<Option<ShareLink>, AppError> {
        fail()
    }
    async fn find_by_token(&mut self, _: &TokenHash) -> Result<Option<ShareLink>, AppError> {
        fail()
    }
    async fn list_for_node(
        &mut self,
        _: TenantId,
        _: NodeId,
        _: &PageRequest,
    ) -> Result<Page<ShareLink>, AppError> {
        fail()
    }
    async fn revoke(&mut self, _: TenantId, _: LinkId, _: Timestamp) -> Result<bool, AppError> {
        fail()
    }
    async fn count_download(&mut self, _: TenantId, _: LinkId) -> Result<bool, AppError> {
        fail()
    }
}

#[async_trait]
impl FileRequestRepo for NotWired {
    async fn insert(&mut self, _: &FileRequest) -> Result<(), AppError> {
        fail()
    }
    async fn get(
        &mut self,
        _: TenantId,
        _: FileRequestId,
    ) -> Result<Option<FileRequest>, AppError> {
        fail()
    }
    async fn find_by_token(&mut self, _: &TokenHash) -> Result<Option<FileRequest>, AppError> {
        fail()
    }
    async fn get_for_update(
        &mut self,
        _: TenantId,
        _: FileRequestId,
    ) -> Result<Option<FileRequest>, AppError> {
        fail()
    }
    async fn list_for_folder(
        &mut self,
        _: TenantId,
        _: NodeId,
        _: Option<&SubjectId>,
        _: &PageRequest,
    ) -> Result<Page<FileRequest>, AppError> {
        fail()
    }
    async fn update(&mut self, _: &FileRequest) -> Result<(), AppError> {
        fail()
    }
    async fn close(
        &mut self,
        _: TenantId,
        _: FileRequestId,
        _: Timestamp,
    ) -> Result<bool, AppError> {
        fail()
    }
    async fn delete(&mut self, _: TenantId, _: FileRequestId) -> Result<bool, AppError> {
        fail()
    }
    async fn record_upload(&mut self, _: &RequestUpload) -> Result<(), AppError> {
        fail()
    }
    async fn remove_upload(&mut self, _: &RequestUpload) -> Result<bool, AppError> {
        fail()
    }
    async fn upload_for_node(
        &mut self,
        _: TenantId,
        _: NodeId,
    ) -> Result<Option<RequestUpload>, AppError> {
        fail()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;

    #[tokio::test]
    async fn every_call_is_not_implemented() {
        let repo: &mut dyn PermissionRepo = NotWired::get();
        let err = repo
            .delete(
                TenantId::from_uuid(uuid::Uuid::nil()),
                PermissionId::from_uuid(uuid::Uuid::nil()),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotImplemented);
    }
}
