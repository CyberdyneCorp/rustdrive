//! The phase-4a ports whose adapter has not landed yet (decision C3 of D-4a.6).
//!
//! Phase 4a adds five transactional repositories (`credentials`, `bucket_aliases`,
//! `dav_locks`, `s3_multipart`, `object_keys`), each implemented by a wave-2 stream
//! (streams.md section 2). Until a stream overrides its `Tx` accessor on `PgTx`, the
//! accessor's default returns [`NotWired`], whose methods fail with 501 `not_implemented`. The
//! fakes implement them all.
//!
//! The reads that working paths make answer "nothing", which is true while no adapter can
//! have stored anything:
//!
//! - `DavLockRepo::covering` and `inside` find no lock. Every write use case asks them
//!   (decision C14), so uploads, renames, trash and restores keep working before the lock
//!   adapter lands.
//! - `BucketAliasRepo::get` and `list` find no alias, so bucket resolution falls through to
//!   "no such bucket".
//! - The sweeps' work lists (`DavLockRepo::delete_expired`, `MultipartRepo::expired`) are
//!   empty, so the `dav.lock_sweep` and `s3.multipart_expiry` singletons idle.
//!
//! Phase-4a task 5.2 removes this file and the accessor defaults.

use async_trait::async_trait;
use rustdrive_domain::{
    BucketAlias, Credential, DavLock, DriveSlug, KeyId, LockToken, MultipartId, NodeId, SubjectId,
    TenantId, Timestamp,
};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};
use crate::ports::{
    BucketAliasRepo, CredentialStore, DavLockRepo, KeyEntry, KeyQuery, MultipartPart,
    MultipartRepo, MultipartUpload, ObjectKeyIndex, StoredCredential,
};

/// A port without an adapter in this build.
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
impl CredentialStore for NotWired {
    async fn insert(&mut self, _: &StoredCredential) -> Result<(), AppError> {
        fail()
    }
    async fn get(&mut self, _: TenantId, _: &KeyId) -> Result<Option<Credential>, AppError> {
        fail()
    }
    async fn list(
        &mut self,
        _: TenantId,
        _: &SubjectId,
        _: &PageRequest,
    ) -> Result<Page<Credential>, AppError> {
        fail()
    }
    async fn find_active(
        &mut self,
        _: &KeyId,
        _: Timestamp,
    ) -> Result<Option<StoredCredential>, AppError> {
        fail()
    }
    async fn delete(&mut self, _: TenantId, _: &KeyId) -> Result<bool, AppError> {
        fail()
    }
    async fn touch(&mut self, _: &KeyId, _: Timestamp) -> Result<bool, AppError> {
        fail()
    }
}

#[async_trait]
impl BucketAliasRepo for NotWired {
    async fn insert(&mut self, _: &BucketAlias) -> Result<bool, AppError> {
        fail()
    }
    async fn get(&mut self, _: TenantId, _: &DriveSlug) -> Result<Option<BucketAlias>, AppError> {
        Ok(None)
    }
    async fn list(&mut self, _: TenantId, _: &PageRequest) -> Result<Page<BucketAlias>, AppError> {
        Ok(Page::last(Vec::new()))
    }
    async fn delete(&mut self, _: TenantId, _: &DriveSlug) -> Result<bool, AppError> {
        fail()
    }
}

#[async_trait]
impl DavLockRepo for NotWired {
    async fn insert(&mut self, _: &DavLock) -> Result<(), AppError> {
        fail()
    }
    async fn get(&mut self, _: TenantId, _: &LockToken) -> Result<Option<DavLock>, AppError> {
        fail()
    }
    async fn covering(
        &mut self,
        _: TenantId,
        _: NodeId,
        _: Timestamp,
    ) -> Result<Vec<DavLock>, AppError> {
        Ok(Vec::new())
    }
    async fn inside(
        &mut self,
        _: TenantId,
        _: NodeId,
        _: Timestamp,
    ) -> Result<Vec<DavLock>, AppError> {
        Ok(Vec::new())
    }
    async fn refresh(
        &mut self,
        _: TenantId,
        _: &LockToken,
        _: Timestamp,
    ) -> Result<bool, AppError> {
        fail()
    }
    async fn delete(&mut self, _: TenantId, _: &LockToken) -> Result<bool, AppError> {
        fail()
    }
    async fn delete_expired(&mut self, _: Timestamp, _: u32) -> Result<u64, AppError> {
        Ok(0)
    }
}

#[async_trait]
impl MultipartRepo for NotWired {
    async fn create(&mut self, _: &MultipartUpload) -> Result<(), AppError> {
        fail()
    }
    async fn get(
        &mut self,
        _: TenantId,
        _: MultipartId,
    ) -> Result<Option<MultipartUpload>, AppError> {
        fail()
    }
    async fn list(
        &mut self,
        _: TenantId,
        _: NodeId,
        _: &PageRequest,
    ) -> Result<Page<MultipartUpload>, AppError> {
        fail()
    }
    async fn put_part(&mut self, _: &MultipartPart) -> Result<Option<MultipartPart>, AppError> {
        fail()
    }
    async fn parts(&mut self, _: TenantId, _: MultipartId) -> Result<Vec<MultipartPart>, AppError> {
        fail()
    }
    async fn delete(&mut self, _: TenantId, _: MultipartId) -> Result<bool, AppError> {
        fail()
    }
    async fn expired(&mut self, _: Timestamp, _: u32) -> Result<Vec<MultipartUpload>, AppError> {
        Ok(Vec::new())
    }
    async fn claim_completion(
        &mut self,
        _: TenantId,
        _: MultipartId,
        _: uuid::Uuid,
        _: Timestamp,
        _: Timestamp,
    ) -> Result<bool, AppError> {
        fail()
    }
    async fn release_completion(
        &mut self,
        _: TenantId,
        _: MultipartId,
        _: uuid::Uuid,
    ) -> Result<(), AppError> {
        fail()
    }
    async fn orphans(
        &mut self,
        _: u32,
    ) -> Result<Vec<crate::ports::multipart_repo::OrphanedPart>, AppError> {
        Ok(Vec::new())
    }
    async fn forget_orphans(
        &mut self,
        _: &[crate::ports::multipart_repo::OrphanedPart],
    ) -> Result<(), AppError> {
        fail()
    }
}

#[async_trait]
impl ObjectKeyIndex for NotWired {
    async fn list(&mut self, _: TenantId, _: &KeyQuery) -> Result<Vec<KeyEntry>, AppError> {
        fail()
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;
    use crate::error::ErrorCode;

    #[tokio::test]
    async fn writes_are_not_implemented_and_working_paths_find_nothing() {
        let t = TenantId::from_uuid(Uuid::from_u128(1));
        let n = NodeId::from_uuid(Uuid::from_u128(2));
        let at = time::OffsetDateTime::UNIX_EPOCH;
        let key = KeyId::generate(&[1; KeyId::RANDOM_BYTES]);
        let repo = NotWired::get();
        let err = CredentialStore::find_active(repo, &key, at)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotImplemented);
        let token = LockToken::new(Uuid::from_u128(3));
        let err = DavLockRepo::delete(repo, t, &token).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotImplemented);
        let query = KeyQuery {
            root: n,
            prefix: String::new(),
            delimiter: true,
            after: None,
            limit: 10,
        };
        let err = ObjectKeyIndex::list(repo, t, &query).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotImplemented);

        assert_eq!(repo.covering(t, n, at).await.unwrap(), [], "no lock");
        assert_eq!(DavLockRepo::delete_expired(repo, at, 10).await.unwrap(), 0);
        assert_eq!(MultipartRepo::expired(repo, at, 10).await.unwrap(), []);
        let name = DriveSlug::parse("invoices").unwrap();
        assert_eq!(BucketAliasRepo::get(repo, t, &name).await.unwrap(), None);
        let page = BucketAliasRepo::list(repo, t, &PageRequest::first(10)).await;
        assert_eq!(page.unwrap().items, []);
    }
}
