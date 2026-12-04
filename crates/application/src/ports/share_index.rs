//! The shared-with-me projection (`share_index`, design D-2.5). Reached through
//! [`crate::uow::Tx::share_index`].
//!
//! One row per direct grant to a user, a group or the organization, written in the same
//! transaction as the grant and its outbox entry. `GET /v1/shared-with-me` reads the rows of
//! the caller, the caller's groups and the caller's organization from here, reads at most
//! 10,000 of them per request (`truncated: true` past that), and confirms each page with one
//! `check_bulk`. It never pages `lookup_resources`: a group or organization grant on a large
//! folder makes Pyloros' lookup walk answer 503.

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

    /// The entries of any of `subjects` (the caller, their groups, their organization), newest
    /// share first. A node shared with several of them appears once per subject.
    async fn list_for(
        &mut self,
        tenant: TenantId,
        subjects: &[Subject],
        page: &PageRequest,
    ) -> Result<Page<ShareEntry>, AppError>;
}
