use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{LinkId, NodeId, ShareLink, TenantId, Timestamp, TokenHash};

use super::{FakeTx, paginate};
use crate::error::AppError;
use crate::ports::ShareLinkRepo;
use crate::ports::page::{Page, PageRequest};

#[derive(Debug, Clone, Default)]
pub struct ShareLinkTable {
    pub links: BTreeMap<(TenantId, LinkId), ShareLink>,
}

impl ShareLinkTable {
    fn link_mut(&mut self, tenant: TenantId, id: LinkId) -> Option<&mut ShareLink> {
        self.links.get_mut(&(tenant, id))
    }
}

#[async_trait]
impl ShareLinkRepo for FakeTx {
    async fn insert(&mut self, link: &ShareLink) -> Result<(), AppError> {
        let table = &mut self.state().share_links;
        if table
            .links
            .values()
            .any(|l| l.token_hash == link.token_hash)
        {
            return Err(AppError::conflict("token hash collision"));
        }
        table.links.insert((link.tenant, link.id), link.clone());
        Ok(())
    }

    async fn get(&mut self, tenant: TenantId, id: LinkId) -> Result<Option<ShareLink>, AppError> {
        Ok(self.state().share_links.links.get(&(tenant, id)).cloned())
    }

    async fn find_by_token(&mut self, hash: &TokenHash) -> Result<Option<ShareLink>, AppError> {
        Ok(self
            .state()
            .share_links
            .links
            .values()
            .find(|l| l.token_hash == *hash)
            .cloned())
    }

    async fn list_for_node(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        page: &PageRequest,
    ) -> Result<Page<ShareLink>, AppError> {
        let mut links: Vec<ShareLink> = self
            .state()
            .share_links
            .links
            .values()
            .filter(|l| l.tenant == tenant && l.node == node)
            .cloned()
            .collect();
        links.sort_by_key(|l| std::cmp::Reverse((l.created_at, l.id)));
        Ok(paginate(links, page))
    }

    async fn revoke(
        &mut self,
        tenant: TenantId,
        id: LinkId,
        at: Timestamp,
    ) -> Result<bool, AppError> {
        let link = self.state().share_links.link_mut(tenant, id);
        Ok(match link {
            Some(l) if l.revoked_at.is_none() => {
                l.revoked_at = Some(at);
                true
            }
            _ => false,
        })
    }

    async fn count_download(&mut self, tenant: TenantId, id: LinkId) -> Result<bool, AppError> {
        let Some(link) = self.state().share_links.link_mut(tenant, id) else {
            return Ok(false);
        };
        if link.may_download().is_err() {
            return Ok(false);
        }
        link.downloads += 1;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{DriveId, LinkId, LinkRole, NodeId, ShareLink, SubjectId, TokenHash};
    use uuid::Uuid;

    use crate::fakes::FakeWorld;
    use crate::ports::Clock;
    use crate::uow::UnitOfWork;

    #[tokio::test]
    async fn links_are_found_by_token_and_count_downloads_up_to_the_cap() {
        let world = FakeWorld::new();
        let t = world.tenant();
        let id = LinkId::from_uuid(Uuid::from_u128(1));
        let link = ShareLink {
            id,
            tenant: t,
            drive: DriveId::from_uuid(Uuid::from_u128(2)),
            node: NodeId::from_uuid(Uuid::from_u128(3)),
            role: LinkRole::View,
            token_hash: TokenHash([9; 32]),
            password_hash: None,
            expires_at: None,
            max_downloads: Some(1),
            downloads: 0,
            created_by: SubjectId::new("o"),
            created_at: world.clock.now(),
            revoked_at: None,
        };
        let mut tx = world.uow.begin().await.unwrap();
        let repo = tx.share_links();
        repo.insert(&link).await.unwrap();
        assert_eq!(
            repo.find_by_token(&TokenHash([9; 32])).await.unwrap(),
            Some(link)
        );
        assert!(
            repo.find_by_token(&TokenHash([8; 32]))
                .await
                .unwrap()
                .is_none()
        );
        assert!(repo.count_download(t, id).await.unwrap());
        assert!(!repo.count_download(t, id).await.unwrap(), "cap reached");
        assert!(repo.revoke(t, id, world.clock.now()).await.unwrap());
        assert!(!repo.revoke(t, id, world.clock.now()).await.unwrap());
    }
}
