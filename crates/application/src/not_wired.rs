//! The phase-6 repositories whose Postgres adapter has not landed yet (decision C22).
//!
//! Phase 6 adds transactional repositories that wave-2 streams implement on `PgTx`
//! (streams.md section 2.1). Until a stream overrides its `Tx` accessor, the accessor's
//! default returns [`NotWired`], whose writes fail with 501 `not_implemented`. The fakes
//! implement them all, and `confirmation_tokens` has its Postgres adapter from wave 1.
//!
//! The reads that working paths make answer "nothing", which is true while no adapter can
//! have stored anything: no pins, no archives, no remote pinning settings, anchoring disabled,
//! a zero balance, no anchors and no sites.
//!
//! Task 7.6 removes this file and the accessor defaults once every adapter has merged.

use async_trait::async_trait;
use rustdrive_domain::{
    AnchoringSettings, ArchiveId, ArweaveArchive, AuditAnchor, Cid, CreditRef, IpfsPin,
    LedgerEntry, NodeId, PinId, RemotePinning, Site, SiteId, SitePath, SiteSlug, SiteSnapshot,
    SnapshotFile, SnapshotId, SubjectId, TenantId, Timestamp, VersionId, Winston,
};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};
use crate::ports::{
    AnchoringSettingsRepo, ArweaveArchiveRepo, AuditAnchorRepo, CreditsRepo, IpfsPinRepo,
    RemotePinningSettingsRepo, SiteRepo, SiteSnapshotRepo,
};

/// A repository without an adapter in this build.
#[derive(Debug, Clone, Copy, Default)]
pub struct NotWired;

impl NotWired {
    /// A `&mut` to the zero-sized `NotWired`; leaking a zero-sized box allocates nothing.
    pub(crate) fn get() -> &'static mut NotWired {
        Box::leak(Box::new(NotWired))
    }
}

fn fail<T>() -> Result<T, AppError> {
    Err(AppError::not_implemented("this repository"))
}

#[async_trait]
impl IpfsPinRepo for NotWired {
    async fn insert(&mut self, _: &IpfsPin) -> Result<(), AppError> {
        fail()
    }
    async fn get(&mut self, _: TenantId, _: PinId) -> Result<Option<IpfsPin>, AppError> {
        Ok(None)
    }
    async fn get_for_update(&mut self, _: TenantId, _: PinId) -> Result<Option<IpfsPin>, AppError> {
        Ok(None)
    }
    async fn live_for_version(
        &mut self,
        _: TenantId,
        _: NodeId,
        _: VersionId,
    ) -> Result<Option<IpfsPin>, AppError> {
        Ok(None)
    }
    async fn for_file(&mut self, _: TenantId, _: NodeId) -> Result<Vec<IpfsPin>, AppError> {
        Ok(Vec::new())
    }
    async fn update(&mut self, _: &IpfsPin) -> Result<bool, AppError> {
        fail()
    }
    async fn count_live_with_cid(
        &mut self,
        _: TenantId,
        _: &Cid,
        _: PinId,
    ) -> Result<u64, AppError> {
        Ok(0)
    }
    async fn orphans(&mut self, _: u32) -> Result<Vec<IpfsPin>, AppError> {
        Ok(Vec::new())
    }
}

#[async_trait]
impl RemotePinningSettingsRepo for NotWired {
    async fn get(&mut self, _: TenantId) -> Result<Option<RemotePinning>, AppError> {
        Ok(None)
    }
    async fn put(&mut self, _: &RemotePinning) -> Result<(), AppError> {
        fail()
    }
    async fn delete(&mut self, _: TenantId) -> Result<bool, AppError> {
        fail()
    }
}

#[async_trait]
impl ArweaveArchiveRepo for NotWired {
    async fn insert(&mut self, _: &ArweaveArchive) -> Result<(), AppError> {
        fail()
    }
    async fn get(&mut self, _: TenantId, _: ArchiveId) -> Result<Option<ArweaveArchive>, AppError> {
        Ok(None)
    }
    async fn get_for_update(
        &mut self,
        _: TenantId,
        _: ArchiveId,
    ) -> Result<Option<ArweaveArchive>, AppError> {
        Ok(None)
    }
    async fn for_file(&mut self, _: TenantId, _: NodeId) -> Result<Vec<ArweaveArchive>, AppError> {
        Ok(Vec::new())
    }
    async fn update(&mut self, _: &ArweaveArchive) -> Result<bool, AppError> {
        fail()
    }
    async fn orphaned(&mut self, _: Timestamp, _: u32) -> Result<Vec<ArweaveArchive>, AppError> {
        Ok(Vec::new())
    }
}

#[async_trait]
impl CreditsRepo for NotWired {
    async fn balance(&mut self, _: TenantId) -> Result<Winston, AppError> {
        Ok(Winston::ZERO)
    }
    async fn grant(
        &mut self,
        _: TenantId,
        _: Winston,
        _: &SubjectId,
        _: Timestamp,
    ) -> Result<Winston, AppError> {
        fail()
    }
    async fn reserve(
        &mut self,
        _: TenantId,
        _: Winston,
        _: CreditRef,
        _: Option<&SubjectId>,
        _: Timestamp,
    ) -> Result<Winston, AppError> {
        fail()
    }
    async fn settle(&mut self, _: TenantId, _: CreditRef, _: Timestamp) -> Result<bool, AppError> {
        fail()
    }
    async fn refund(&mut self, _: TenantId, _: CreditRef, _: Timestamp) -> Result<bool, AppError> {
        fail()
    }
    async fn ledger(
        &mut self,
        _: TenantId,
        _: &PageRequest,
    ) -> Result<Page<LedgerEntry>, AppError> {
        Ok(Page::last(Vec::new()))
    }
}

#[async_trait]
impl AnchoringSettingsRepo for NotWired {
    async fn get(&mut self, tenant: TenantId) -> Result<AnchoringSettings, AppError> {
        Ok(AnchoringSettings::disabled(tenant))
    }
    async fn put(&mut self, _: &AnchoringSettings) -> Result<(), AppError> {
        fail()
    }
    async fn enabled(&mut self) -> Result<Vec<AnchoringSettings>, AppError> {
        Ok(Vec::new())
    }
}

#[async_trait]
impl AuditAnchorRepo for NotWired {
    async fn insert(&mut self, _: &AuditAnchor) -> Result<bool, AppError> {
        fail()
    }
    async fn get_for_update(
        &mut self,
        _: TenantId,
        _: i64,
    ) -> Result<Option<AuditAnchor>, AppError> {
        Ok(None)
    }
    async fn newest(&mut self, _: TenantId) -> Result<Option<AuditAnchor>, AppError> {
        Ok(None)
    }
    async fn update(&mut self, _: &AuditAnchor) -> Result<bool, AppError> {
        fail()
    }
    async fn list(&mut self, _: TenantId, _: &PageRequest) -> Result<Page<AuditAnchor>, AppError> {
        Ok(Page::last(Vec::new()))
    }
    async fn newest_checkpoint(&mut self, _: TenantId) -> Result<Option<i64>, AppError> {
        fail()
    }
}

#[async_trait]
impl SiteRepo for NotWired {
    async fn insert(&mut self, _: &Site) -> Result<(), AppError> {
        fail()
    }
    async fn get(&mut self, _: TenantId, _: SiteId) -> Result<Option<Site>, AppError> {
        Ok(None)
    }
    async fn live_for_folder(&mut self, _: TenantId, _: NodeId) -> Result<Option<Site>, AppError> {
        Ok(None)
    }
    async fn by_slug(&mut self, _: &SiteSlug) -> Result<Option<Site>, AppError> {
        Ok(None)
    }
    async fn update(&mut self, _: &Site) -> Result<bool, AppError> {
        fail()
    }
    async fn list(
        &mut self,
        _: TenantId,
        _: Option<&SubjectId>,
        _: &PageRequest,
    ) -> Result<Page<Site>, AppError> {
        Ok(Page::last(Vec::new()))
    }
    async fn published_ipfs(&mut self, _: Option<SiteId>, _: u32) -> Result<Vec<Site>, AppError> {
        Ok(Vec::new())
    }
}

#[async_trait]
impl SiteSnapshotRepo for NotWired {
    async fn insert(&mut self, _: &SiteSnapshot, _: &[SnapshotFile]) -> Result<(), AppError> {
        fail()
    }
    async fn get(&mut self, _: TenantId, _: SnapshotId) -> Result<Option<SiteSnapshot>, AppError> {
        Ok(None)
    }
    async fn file(
        &mut self,
        _: TenantId,
        _: SnapshotId,
        _: &SitePath,
    ) -> Result<Option<SnapshotFile>, AppError> {
        Ok(None)
    }
    async fn files_under(
        &mut self,
        _: TenantId,
        _: SnapshotId,
        _: &SitePath,
        _: u32,
    ) -> Result<Vec<SnapshotFile>, AppError> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;
    use crate::error::ErrorCode;

    #[tokio::test]
    async fn reads_answer_nothing_and_writes_answer_501() {
        let t = TenantId::from_uuid(Uuid::from_u128(1));
        let node = NodeId::from_uuid(Uuid::from_u128(2));
        let mut nw = NotWired;
        assert_eq!(IpfsPinRepo::for_file(&mut nw, t, node).await.unwrap(), []);
        assert!(
            !AnchoringSettingsRepo::get(&mut nw, t)
                .await
                .unwrap()
                .enabled
        );
        assert_eq!(
            CreditsRepo::balance(&mut nw, t).await.unwrap(),
            Winston::ZERO
        );
        assert_eq!(
            SiteRepo::published_ipfs(&mut nw, None, 10).await.unwrap(),
            []
        );
        let err = RemotePinningSettingsRepo::delete(&mut nw, t)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotImplemented);
        let err = SiteRepo::update(&mut nw, &sample_site(t))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotImplemented);
    }

    fn sample_site(tenant: TenantId) -> Site {
        Site {
            id: SiteId::from_uuid(Uuid::from_u128(3)),
            tenant,
            folder: NodeId::from_uuid(Uuid::from_u128(4)),
            slug: SiteSlug::parse("blog", &[]).unwrap(),
            target: rustdrive_domain::SiteTarget::Rustdrive,
            state: rustdrive_domain::SiteState::Published,
            current_snapshot: None,
            spa_fallback: false,
            listings: false,
            csp: None,
            custom_domain: None,
            sealed_ipns_key: None,
            ipns_kek_version: None,
            ipns_name: None,
            ipfs_root_cid: None,
            arweave_manifest_id: None,
            arns_name: None,
            published_by: SubjectId::new("alice"),
            published_at: Timestamp::UNIX_EPOCH,
            unpublished_at: None,
        }
    }
}
