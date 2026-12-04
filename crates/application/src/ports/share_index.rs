//! The shared-with-me projection (`share_index`, design D-2.5). Reached through
//! [`crate::uow::Tx::share_index`].
//!
//! One row per direct grant, written in the same transaction as the grant and its outbox
//! entry. `GET /v1/shared-with-me` reads user rows from here and merges group and organization
//! grants from `lookup_resources`.

use async_trait::async_trait;
use rustdrive_domain::{NodeId, ShareRole, Subject, SubjectId, TenantId, Timestamp};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};

/// One shared node, as its grantee sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareEntry {
    pub tenant: TenantId,
    pub subject: Subject,
    pub node: NodeId,
    pub role: ShareRole,
    pub shared_by: SubjectId,
    pub shared_at: Timestamp,
}

#[async_trait]
pub trait ShareIndex: Send {
    /// Adds the entry, or updates role, sharer and time of the subject's entry on the node.
    async fn upsert(&mut self, entry: &ShareEntry) -> Result<(), AppError>;

    /// Removes the subject's entry on the node; returns whether it existed.
    async fn remove(
        &mut self,
        tenant: TenantId,
        subject: &Subject,
        node: NodeId,
    ) -> Result<bool, AppError>;

    /// The subject's entries, newest share first.
    async fn list_for(
        &mut self,
        tenant: TenantId,
        subject: &Subject,
        page: &PageRequest,
    ) -> Result<Page<ShareEntry>, AppError>;
}
