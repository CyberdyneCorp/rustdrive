//! Published sites (`sites`, phase 6 C15). Reached through [`crate::uow::Tx::sites`]; the
//! Postgres adapter is W2-SITES-CORE's.

use async_trait::async_trait;
use rustdrive_domain::{NodeId, Site, SiteId, SiteSlug, SubjectId, TenantId};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};

#[async_trait]
pub trait SiteRepo: Send {
    /// Inserts a site. A slug another live site uses, in any tenant, is 409 `slug_taken`
    /// ([`AppError::slug_taken`]); a second live site of the folder is `conflict`.
    async fn insert(&mut self, site: &Site) -> Result<(), AppError>;

    async fn get(&mut self, tenant: TenantId, id: SiteId) -> Result<Option<Site>, AppError>;

    /// The folder's live (not unpublished) site, locked until the transaction ends.
    async fn live_for_folder(
        &mut self,
        tenant: TenantId,
        folder: NodeId,
    ) -> Result<Option<Site>, AppError>;

    /// The live site with `slug`, across tenants: the `sites` role's host lookup.
    async fn by_slug(&mut self, slug: &SiteSlug) -> Result<Option<Site>, AppError>;

    /// Replaces the mutable fields. A slug change to a taken slug is `slug_taken`. Returns
    /// whether the row exists.
    async fn update(&mut self, site: &Site) -> Result<bool, AppError>;

    /// The tenant's sites, newest first; only `publisher`'s when given (tenant admins list
    /// every site).
    async fn list(
        &mut self,
        tenant: TenantId,
        publisher: Option<&SubjectId>,
        page: &PageRequest,
    ) -> Result<Page<Site>, AppError>;

    /// Published IPFS sites across tenants, by ID after `after` (the
    /// `sites.ipns_republish` singleton).
    async fn published_ipfs(
        &mut self,
        after: Option<SiteId>,
        limit: u32,
    ) -> Result<Vec<Site>, AppError>;
}
