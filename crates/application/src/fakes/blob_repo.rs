use std::collections::{BTreeMap, HashSet};

use async_trait::async_trait;
use rustdrive_domain::{
    Blob, BlobId, BlobState, KekState, KekVersion, Locator, TenantId, Timestamp,
};

use super::FakeTx;
use super::tenant_repo::TenantTable;
use crate::error::AppError;
use crate::ports::BlobRepo;
use crate::ports::blob_repo::{GcBlob, GcCursor, GcTenant, KeyRange, KeyedBlob};

#[derive(Debug, Clone, Default)]
pub struct BlobTable {
    pub blobs: BTreeMap<BlobId, Blob>,
    /// GC marks, as the Postgres trigger keeps them (absent: never marked).
    pub gc: BTreeMap<BlobId, GcMarks>,
    /// Reconciliation's orphan sightings: first and last seen.
    pub sightings: BTreeMap<(TenantId, String), (Timestamp, Timestamp)>,
}

/// `gc_candidate_at` and `gc_revived_at` of one blob.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GcMarks {
    pub candidate_at: Option<Timestamp>,
    pub revived_at: Option<Timestamp>,
}

impl BlobTable {
    fn find_mut(&mut self, tenant: TenantId, id: BlobId) -> Result<&mut Blob, AppError> {
        self.blobs
            .get_mut(&id)
            .filter(|b| b.tenant == tenant)
            .ok_or_else(AppError::not_found)
    }

    /// Marks `id` as a GC candidate since `at`, as if its count had dropped to zero then (the
    /// back-fill of migration 1000, or a test's setup).
    pub fn mark(&mut self, id: BlobId, at: Timestamp) {
        self.gc.entry(id).or_default().candidate_at = Some(at);
    }

    /// The trigger of migration 1000 on a count change of `blob` to `new`.
    fn on_refcount(&mut self, blob: &Blob, new: u64, now: Timestamp) -> Result<(), AppError> {
        if new > blob.refcount && blob.state == BlobState::Collecting {
            return Err(AppError::conflict("the blob is being collected"));
        }
        let marks = self.gc.entry(blob.id).or_default();
        if new == 0 && blob.refcount > 0 {
            marks.candidate_at = marks.candidate_at.or(Some(now));
        } else if new > 0 && blob.refcount == 0 && marks.candidate_at.is_some() {
            marks.candidate_at = None;
            marks.revived_at = Some(now);
        }
        Ok(())
    }

    fn gc_view(&self, blob: &Blob) -> GcBlob {
        GcBlob {
            tenant: blob.tenant,
            id: blob.id,
            object_key: blob.object_key.clone(),
            size: blob.size,
            state: blob.state,
            marked_at: self.gc.get(&blob.id).and_then(|m| m.candidate_at),
        }
    }
}

/// Whether the KEK version `blob` is wrapped under was shredded.
fn kek_destroyed(tenants: &TenantTable, blob: &Blob) -> bool {
    tenants
        .keks
        .get(&(blob.tenant, blob.kek_version))
        .is_some_and(|k| k.state == KekState::Destroyed)
}

/// Whether `key` lies in `range` (byte order, as the object listing sorts).
fn in_range(key: &str, range: &KeyRange<'_>) -> bool {
    key.starts_with(range.prefix)
        && range.after.is_none_or(|a| key > a)
        && range.upto.is_none_or(|u| key <= u)
}

#[async_trait]
impl BlobRepo for FakeTx {
    async fn get(&mut self, tenant: TenantId, id: BlobId) -> Result<Option<Blob>, AppError> {
        let blobs = &self.state().blobs.blobs;
        Ok(blobs.get(&id).filter(|b| b.tenant == tenant).cloned())
    }

    async fn find_by_locator(
        &mut self,
        tenant: TenantId,
        locator: &Locator,
    ) -> Result<Option<Blob>, AppError> {
        let state = self.state();
        Ok(state
            .blobs
            .blobs
            .values()
            .find(|b| b.tenant == tenant && b.locator.as_ref() == Some(locator))
            .filter(|b| b.state == BlobState::Active && !kek_destroyed(&state.tenants, b))
            .cloned())
    }

    async fn insert_or_get(&mut self, blob: &Blob) -> Result<Blob, AppError> {
        if let Some(locator) = &blob.locator {
            let state = self.state();
            let unreadable = state
                .blobs
                .blobs
                .values()
                .find(|b| b.tenant == blob.tenant && b.locator.as_ref() == Some(locator))
                .filter(|b| kek_destroyed(&state.tenants, b))
                .map(|b| b.id);
            if let Some(id) = unreadable {
                self.destroy(blob.tenant, id).await?;
            }
        }
        if let Some(locator) = &blob.locator
            && let Some(existing) = self.find_by_locator(blob.tenant, locator).await?
        {
            return Ok(existing);
        }
        self.state().blobs.blobs.insert(blob.id, blob.clone());
        Ok(blob.clone())
    }

    async fn add_refs(
        &mut self,
        tenant: TenantId,
        id: BlobId,
        delta: i64,
    ) -> Result<u64, AppError> {
        let now = self.now();
        let table = &mut self.state().blobs;
        let blob = table.find_mut(tenant, id)?.clone();
        let next = blob
            .refcount
            .checked_add_signed(delta)
            .ok_or_else(|| AppError::conflict("reference count would go below zero"))?;
        table.on_refcount(&blob, next, now)?;
        table.find_mut(tenant, id)?.refcount = next;
        Ok(next)
    }

    async fn destroy(&mut self, tenant: TenantId, id: BlobId) -> Result<(), AppError> {
        let blob = self.state().blobs.find_mut(tenant, id)?;
        blob.wrapped_dek = None;
        blob.locator = None;
        // A blob being collected stays collected: GC deletes it either way.
        if blob.state != BlobState::Collecting {
            blob.state = BlobState::Destroyed;
        }
        Ok(())
    }

    async fn needing_rewrap(
        &mut self,
        tenant: TenantId,
        target: KekVersion,
        after: Option<BlobId>,
        limit: u16,
    ) -> Result<Vec<Blob>, AppError> {
        let blobs = &self.state().blobs.blobs;
        Ok(blobs
            .values()
            .filter(|b| b.tenant == tenant && b.state == BlobState::Active)
            .filter(|b| b.kek_version != target && after.is_none_or(|a| b.id > a))
            .take(usize::from(limit))
            .cloned()
            .collect())
    }

    async fn rewrap(
        &mut self,
        tenant: TenantId,
        id: BlobId,
        wrapped_dek: &[u8],
        version: KekVersion,
    ) -> Result<(), AppError> {
        let blob = self.state().blobs.find_mut(tenant, id)?;
        if blob.state != BlobState::Active {
            // Shredding wins over a concurrent rotation: never resurrect a DEK.
            return Ok(());
        }
        blob.wrapped_dek = Some(wrapped_dek.to_vec());
        blob.kek_version = version;
        Ok(())
    }

    /// Fake transactions are serial, so there is nothing to wait for.
    async fn lock_object_key(&mut self, _tenant: TenantId, _key: &str) -> Result<(), AppError> {
        Ok(())
    }

    async fn gc_candidates(
        &mut self,
        marked_before: Timestamp,
        after: Option<GcCursor>,
        limit: u16,
    ) -> Result<Vec<GcBlob>, AppError> {
        let table = &self.state().blobs;
        let past =
            |g: &GcBlob| after.is_none_or(|c| (g.marked_at, g.id) > (Some(c.marked_at), c.id));
        let mut found: Vec<GcBlob> = table
            .blobs
            .values()
            .filter(|b| b.refcount == 0 && b.state != BlobState::Collecting)
            .map(|b| table.gc_view(b))
            .filter(|g| g.marked_at.is_some_and(|at| at <= marked_before))
            .filter(past)
            .collect();
        found.sort_by_key(|g| (g.marked_at, g.id));
        found.truncate(usize::from(limit));
        Ok(found)
    }

    async fn claim_for_collection(
        &mut self,
        tenant: TenantId,
        ids: &[BlobId],
    ) -> Result<Vec<BlobId>, AppError> {
        let table = &mut self.state().blobs;
        let mut claimed = Vec::new();
        for id in ids {
            let Ok(blob) = table.find_mut(tenant, *id) else {
                continue;
            };
            if blob.refcount == 0 && blob.state != BlobState::Collecting {
                blob.state = BlobState::Collecting;
                blob.locator = None;
                claimed.push(*id);
            }
        }
        Ok(claimed)
    }

    async fn collecting(&mut self, limit: u16) -> Result<Vec<GcBlob>, AppError> {
        let table = &self.state().blobs;
        let mut found: Vec<GcBlob> = table
            .blobs
            .values()
            .filter(|b| b.state == BlobState::Collecting)
            .map(|b| table.gc_view(b))
            .collect();
        found.sort_by_key(|g| (g.tenant, g.id));
        found.truncate(usize::from(limit));
        Ok(found)
    }

    async fn active_holder_of_key(
        &mut self,
        tenant: TenantId,
        object_key: &str,
    ) -> Result<Option<BlobId>, AppError> {
        let blobs = &self.state().blobs.blobs;
        Ok(blobs
            .values()
            .find(|b| {
                b.tenant == tenant && b.state == BlobState::Active && b.object_key == object_key
            })
            .map(|b| b.id))
    }

    async fn finish_collection(&mut self, tenant: TenantId, id: BlobId) -> Result<bool, AppError> {
        // The foreign keys of `thumbnails` (1500) do not cascade: `drop_thumbnails` goes first.
        if self.state().thumbnails.references(tenant, id) {
            return Err(AppError::internal(
                "blobs: a thumbnail still names the blob",
            ));
        }
        // Nor do those of `ai_insights` (1600).
        if self.state().insights.references(tenant, id) {
            return Err(AppError::internal("blobs: insights still name the blob"));
        }
        let table = &mut self.state().blobs;
        let collecting = table
            .blobs
            .get(&id)
            .is_some_and(|b| b.tenant == tenant && b.state == BlobState::Collecting);
        if collecting {
            table.blobs.remove(&id);
            table.gc.remove(&id);
        }
        Ok(collecting)
    }

    async fn revived_between(
        &mut self,
        after: Timestamp,
        upto: Timestamp,
    ) -> Result<u64, AppError> {
        let marks = self.state().blobs.gc.values();
        let revived = marks.filter_map(|m| m.revived_at);
        Ok(revived.filter(|at| *at > after && *at <= upto).count() as u64)
    }

    async fn gc_tenants(&mut self) -> Result<Vec<GcTenant>, AppError> {
        let tenants = &self.state().tenants.tenants;
        Ok(tenants
            .values()
            .map(|t| GcTenant {
                id: t.id,
                short_id: t.short_id.clone(),
            })
            .collect())
    }

    async fn active_keys(
        &mut self,
        tenant: TenantId,
        range: KeyRange<'_>,
        limit: u16,
    ) -> Result<Vec<KeyedBlob>, AppError> {
        let blobs = &self.state().blobs.blobs;
        let mut found: Vec<KeyedBlob> = blobs
            .values()
            .filter(|b| b.tenant == tenant && b.state == BlobState::Active)
            .filter(|b| in_range(&b.object_key, &range))
            .map(|b| KeyedBlob {
                id: b.id,
                object_key: b.object_key.clone(),
            })
            .collect();
        found.sort_by(|a, b| a.object_key.cmp(&b.object_key));
        found.truncate(usize::from(limit));
        Ok(found)
    }

    async fn referenced_keys(
        &mut self,
        tenant: TenantId,
        keys: &[String],
    ) -> Result<HashSet<String>, AppError> {
        let state = self.state();
        let mut named: HashSet<&str> = HashSet::new();
        let rows = state.blobs.blobs.values().filter(|b| b.tenant == tenant);
        named.extend(rows.map(|b| b.object_key.as_str()));
        let uploads = state
            .uploads
            .uploads
            .values()
            .filter(|u| u.tenant == tenant);
        named.extend(uploads.map(|u| u.staging_key.as_str()));
        let parts = state
            .s3_multipart
            .parts
            .iter()
            .filter(|(k, _)| k.0 == tenant);
        named.extend(parts.map(|(_, p)| p.staging_key.as_str()));
        let orphans = state
            .s3_multipart
            .orphans
            .iter()
            .filter(|o| o.tenant == tenant);
        named.extend(orphans.map(|o| o.staging_key.as_str()));
        Ok(keys
            .iter()
            .filter(|k| named.contains(k.as_str()))
            .cloned()
            .collect())
    }

    async fn sight_orphans(
        &mut self,
        tenant: TenantId,
        keys: &[String],
        now: Timestamp,
    ) -> Result<Vec<(String, Timestamp)>, AppError> {
        let sightings = &mut self.state().blobs.sightings;
        Ok(keys
            .iter()
            .map(|key| {
                let seen = sightings
                    .entry((tenant, key.clone()))
                    .and_modify(|(_, last)| *last = (*last).max(now))
                    .or_insert((now, now));
                (key.clone(), seen.0)
            })
            .collect())
    }

    async fn forget_orphan(&mut self, tenant: TenantId, object_key: &str) -> Result<(), AppError> {
        let sightings = &mut self.state().blobs.sightings;
        sightings.remove(&(tenant, object_key.to_owned()));
        Ok(())
    }

    async fn prune_orphan_sightings(
        &mut self,
        tenant: TenantId,
        seen_before: Timestamp,
    ) -> Result<u64, AppError> {
        let sightings = &mut self.state().blobs.sightings;
        let before = sightings.len();
        sightings.retain(|(t, _), (_, last)| *t != tenant || *last >= seen_before);
        Ok((before - sightings.len()) as u64)
    }
}
