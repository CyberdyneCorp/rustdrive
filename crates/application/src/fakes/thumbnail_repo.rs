//! `ThumbnailRepo` over the fake state, with the keys of migration 1500: both blobs must be the
//! tenant's, a picture belongs to one record, and a ready record is never replaced.

use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{
    BlobId, BlobState, KekState, KekVersion, TenantId, Thumbnail, ThumbnailSize, ThumbnailState,
};

use super::blob_repo::BlobTable;
use super::{FakeState, FakeTx};
use crate::error::AppError;
use crate::ports::ThumbnailRepo;

type Key = (TenantId, BlobId, ThumbnailSize);

#[derive(Debug, Clone, Default)]
pub struct ThumbnailTable {
    pub rows: BTreeMap<Key, Thumbnail>,
}

impl ThumbnailTable {
    /// Whether a record names blob `id` of `tenant`, as its source or its picture: the foreign
    /// keys that keep the blob's row.
    pub fn references(&self, tenant: TenantId, id: BlobId) -> bool {
        self.rows
            .values()
            .any(|t| t.tenant == tenant && (t.source == id || t.blob() == Some(id)))
    }

    /// Another record that shows `picture`.
    fn shows_elsewhere(&self, key: Key, picture: BlobId) -> bool {
        self.rows
            .iter()
            .any(|(other, t)| *other != key && t.tenant == key.0 && t.blob() == Some(picture))
    }
}

fn is_the_tenants(blobs: &BlobTable, tenant: TenantId, id: BlobId) -> bool {
    blobs.blobs.get(&id).is_some_and(|b| b.tenant == tenant)
}

/// What `PostgreSQL` refuses with a foreign key, a unique index or a CHECK.
fn check(state: &FakeState, key: Key, thumbnail: &Thumbnail) -> Result<(), AppError> {
    let blobs = &state.blobs;
    let source_ok = is_the_tenants(blobs, thumbnail.tenant, thumbnail.source);
    let picture_ok = thumbnail.blob().is_none_or(|picture| {
        picture != thumbnail.source
            && is_the_tenants(blobs, thumbnail.tenant, picture)
            && !state.thumbnails.shows_elsewhere(key, picture)
    });
    if source_ok && picture_ok && thumbnail.decoder_version >= 1 {
        Ok(())
    } else {
        Err(AppError::internal(
            "thumbnails: a key or check refused the row",
        ))
    }
}

#[async_trait]
impl ThumbnailRepo for FakeTx {
    async fn find(
        &mut self,
        tenant: TenantId,
        source: BlobId,
        size: ThumbnailSize,
    ) -> Result<Option<Thumbnail>, AppError> {
        Ok(self
            .state()
            .thumbnails
            .rows
            .get(&(tenant, source, size))
            .copied())
    }

    /// The fake has no row locks: a transaction holds the whole state.
    async fn lock_source(
        &mut self,
        tenant: TenantId,
        source: BlobId,
        kek: KekVersion,
    ) -> Result<bool, AppError> {
        let state = self.state();
        let readable = |version: KekVersion| {
            let kek = state.tenants.keks.get(&(tenant, version));
            kek.is_some_and(|k| k.state != KekState::Destroyed)
        };
        let source_ok = state.blobs.blobs.get(&source).is_some_and(|b| {
            b.tenant == tenant
                && b.state == BlobState::Active
                && b.refcount > 0
                && readable(b.kek_version)
        });
        Ok(source_ok && readable(kek))
    }

    async fn record(&mut self, thumbnail: &Thumbnail) -> Result<bool, AppError> {
        let key = (thumbnail.tenant, thumbnail.source, thumbnail.size);
        let state = self.state();
        let existing = state.thumbnails.rows.get(&key);
        if existing.is_some_and(|t| t.outcome.state() == ThumbnailState::Ready) {
            return Ok(false);
        }
        check(state, key, thumbnail)?;
        state.thumbnails.rows.insert(key, *thumbnail);
        Ok(true)
    }

    async fn drop_by_source(
        &mut self,
        tenant: TenantId,
        sources: &[BlobId],
    ) -> Result<Vec<Thumbnail>, AppError> {
        let rows = &mut self.state().thumbnails.rows;
        let keys: Vec<Key> = rows
            .keys()
            .filter(|(t, source, _)| *t == tenant && sources.contains(source))
            .copied()
            .collect();
        Ok(keys.iter().filter_map(|key| rows.remove(key)).collect())
    }

    async fn sources(
        &mut self,
        tenant: TenantId,
        after: Option<BlobId>,
        limit: u16,
    ) -> Result<Vec<BlobId>, AppError> {
        let mut sources: Vec<BlobId> = self
            .state()
            .thumbnails
            .rows
            .keys()
            .filter(|(t, source, _)| *t == tenant && after.is_none_or(|a| *source > a))
            .map(|(_, source, _)| *source)
            .collect();
        sources.sort_unstable();
        sources.dedup();
        sources.truncate(usize::from(limit));
        Ok(sources)
    }
}
