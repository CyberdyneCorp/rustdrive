use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{NodeId, Site, SiteId, SiteSlug, SiteState, SubjectId, TenantId};

use super::{FakeTx, paginate};
use crate::error::AppError;
use crate::ports::SiteRepo;
use crate::ports::page::{Page, PageRequest};

#[derive(Debug, Clone, Default)]
pub struct SiteTable {
    pub sites: BTreeMap<(TenantId, SiteId), Site>,
}

fn is_live(site: &Site) -> bool {
    site.state != SiteState::Unpublished
}

impl SiteTable {
    /// The unique rules Postgres enforces with partial indexes: one live site per slug in the
    /// installation and one per folder.
    fn check_unique(&self, site: &Site) -> Result<(), AppError> {
        let others = self
            .sites
            .values()
            .filter(|s| s.id != site.id && is_live(s));
        for other in others.filter(|_| is_live(site)) {
            if other.slug == site.slug {
                return Err(AppError::slug_taken());
            }
            if (other.tenant, other.folder) == (site.tenant, site.folder) {
                return Err(AppError::conflict(
                    "the folder already has a published site",
                ));
            }
        }
        Ok(())
    }
}

#[async_trait]
impl SiteRepo for FakeTx {
    async fn insert(&mut self, site: &Site) -> Result<(), AppError> {
        let table = &mut self.state().sites;
        table.check_unique(site)?;
        table.sites.insert((site.tenant, site.id), site.clone());
        Ok(())
    }

    async fn get(&mut self, tenant: TenantId, id: SiteId) -> Result<Option<Site>, AppError> {
        Ok(self.state().sites.sites.get(&(tenant, id)).cloned())
    }

    async fn live_for_folder(
        &mut self,
        tenant: TenantId,
        folder: NodeId,
    ) -> Result<Option<Site>, AppError> {
        let table = &self.state().sites.sites;
        Ok(table
            .values()
            .find(|s| s.tenant == tenant && s.folder == folder && is_live(s))
            .cloned())
    }

    async fn by_slug(&mut self, slug: &SiteSlug) -> Result<Option<Site>, AppError> {
        let table = &self.state().sites.sites;
        Ok(table
            .values()
            .find(|s| &s.slug == slug && is_live(s))
            .cloned())
    }

    async fn update(&mut self, site: &Site) -> Result<bool, AppError> {
        let table = &mut self.state().sites;
        if !table.sites.contains_key(&(site.tenant, site.id)) {
            return Ok(false);
        }
        table.check_unique(site)?;
        table.sites.insert((site.tenant, site.id), site.clone());
        Ok(true)
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        publisher: Option<&SubjectId>,
        page: &PageRequest,
    ) -> Result<Page<Site>, AppError> {
        let mut sites: Vec<Site> = self
            .state()
            .sites
            .sites
            .values()
            .filter(|s| s.tenant == tenant && publisher.is_none_or(|p| &s.published_by == p))
            .cloned()
            .collect();
        sites.sort_by_key(|s| std::cmp::Reverse((s.published_at, s.id)));
        Ok(paginate(sites, page))
    }

    async fn published_ipfs(
        &mut self,
        after: Option<SiteId>,
        limit: u32,
    ) -> Result<Vec<Site>, AppError> {
        let mut sites: Vec<Site> = self
            .state()
            .sites
            .sites
            .values()
            .filter(|s| s.state == SiteState::Published)
            .filter(|s| s.target == rustdrive_domain::SiteTarget::Ipfs)
            .filter(|s| after.is_none_or(|a| s.id > a))
            .cloned()
            .collect();
        sites.sort_by_key(|s| s.id);
        sites.truncate(limit as usize);
        Ok(sites)
    }
}
