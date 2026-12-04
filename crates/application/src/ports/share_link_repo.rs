//! Share links (`share_links`). Reached through [`crate::uow::Tx::share_links`].
//!
//! A link is found by the SHA-256 of its token, across tenants: the token is the only thing an
//! anonymous caller presents, and resolution never calls the `ReBAC` graph (decision B8).

use async_trait::async_trait;
use rustdrive_domain::{LinkId, NodeId, ShareLink, TenantId, Timestamp, TokenHash};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};

#[async_trait]
pub trait ShareLinkRepo: Send {
    async fn insert(&mut self, link: &ShareLink) -> Result<(), AppError>;

    async fn get(&mut self, tenant: TenantId, id: LinkId) -> Result<Option<ShareLink>, AppError>;

    /// The link whose token hashes to `hash`, in any tenant, revoked or not (a revoked link
    /// answers 410, an unknown one 404).
    async fn find_by_token(&mut self, hash: &TokenHash) -> Result<Option<ShareLink>, AppError>;

    /// The node's links, newest first.
    async fn list_for_node(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        page: &PageRequest,
    ) -> Result<Page<ShareLink>, AppError>;

    /// Marks the link revoked at `at`; returns whether it was live.
    async fn revoke(
        &mut self,
        tenant: TenantId,
        id: LinkId,
        at: Timestamp,
    ) -> Result<bool, AppError>;

    /// Counts one download if the cap allows it, atomically; returns whether it was counted.
    async fn count_download(&mut self, tenant: TenantId, id: LinkId) -> Result<bool, AppError>;
}
