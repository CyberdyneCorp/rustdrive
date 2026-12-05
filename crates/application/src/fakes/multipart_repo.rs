use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use rustdrive_domain::{MultipartId, NodeId, TenantId, Timestamp};
use uuid::Uuid;

use super::{FakeTx, paginate};
use crate::error::AppError;
use crate::ports::multipart_repo::OrphanedPart;
use crate::ports::page::{Page, PageRequest};
use crate::ports::{MultipartPart, MultipartRepo, MultipartUpload};

#[derive(Debug, Clone, Default)]
pub struct MultipartTable {
    pub uploads: BTreeMap<(TenantId, MultipartId), MultipartUpload>,
    pub parts: BTreeMap<(TenantId, MultipartId, u16), MultipartPart>,
    /// Deleted parts and replaced staging keys, as the Postgres trigger records them (a
    /// deleted root's cascade is not modelled; tests seed those).
    pub orphans: BTreeSet<OrphanedPart>,
    /// Completion claims: token and end.
    pub claims: BTreeMap<(TenantId, MultipartId), (Uuid, Timestamp)>,
}

#[async_trait]
impl MultipartRepo for FakeTx {
    async fn create(&mut self, upload: &MultipartUpload) -> Result<(), AppError> {
        let table = &mut self.state().s3_multipart.uploads;
        if table.contains_key(&(upload.tenant, upload.id)) {
            return Err(AppError::conflict("the upload exists"));
        }
        table.insert((upload.tenant, upload.id), upload.clone());
        Ok(())
    }

    async fn get(
        &mut self,
        tenant: TenantId,
        id: MultipartId,
    ) -> Result<Option<MultipartUpload>, AppError> {
        Ok(self
            .state()
            .s3_multipart
            .uploads
            .get(&(tenant, id))
            .cloned())
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        root: NodeId,
        page: &PageRequest,
    ) -> Result<Page<MultipartUpload>, AppError> {
        let mut uploads: Vec<MultipartUpload> = self
            .state()
            .s3_multipart
            .uploads
            .values()
            .filter(|u| u.tenant == tenant && u.root == root)
            .cloned()
            .collect();
        uploads.sort_by(|a, b| (&a.key, a.id).cmp(&(&b.key, b.id)));
        Ok(paginate(uploads, page))
    }

    async fn put_part(&mut self, part: &MultipartPart) -> Result<Option<MultipartPart>, AppError> {
        let table = &mut self.state().s3_multipart;
        if !table.uploads.contains_key(&(part.tenant, part.upload)) {
            return Err(AppError::not_found());
        }
        let key = (part.tenant, part.upload, part.number);
        let replaced = table.parts.insert(key, part.clone());
        if let Some(old) = replaced
            .as_ref()
            .filter(|o| o.staging_key != part.staging_key)
        {
            // As the Postgres trigger does.
            table.orphans.insert(OrphanedPart {
                tenant: old.tenant,
                staging_key: old.staging_key.clone(),
            });
        }
        Ok(replaced)
    }

    async fn parts(
        &mut self,
        tenant: TenantId,
        upload: MultipartId,
    ) -> Result<Vec<MultipartPart>, AppError> {
        let table = &self.state().s3_multipart.parts;
        Ok(table
            .range((tenant, upload, 0)..=(tenant, upload, u16::MAX))
            .map(|(_, p)| p.clone())
            .collect())
    }

    async fn delete(&mut self, tenant: TenantId, id: MultipartId) -> Result<bool, AppError> {
        let table = &mut self.state().s3_multipart;
        let mut orphans = Vec::new();
        table.parts.retain(|(t, u, _), part| {
            let keep = (*t, *u) != (tenant, id);
            if !keep {
                orphans.push(OrphanedPart {
                    tenant: *t,
                    staging_key: part.staging_key.clone(),
                });
            }
            keep
        });
        // As the Postgres trigger does.
        table.orphans.extend(orphans);
        table.claims.remove(&(tenant, id));
        Ok(table.uploads.remove(&(tenant, id)).is_some())
    }

    async fn claim_completion(
        &mut self,
        tenant: TenantId,
        id: MultipartId,
        token: Uuid,
        now: Timestamp,
        until: Timestamp,
    ) -> Result<bool, AppError> {
        let table = &mut self.state().s3_multipart;
        if !table.uploads.contains_key(&(tenant, id)) {
            return Ok(false);
        }
        let free = table
            .claims
            .get(&(tenant, id))
            .is_none_or(|(holder, end)| *holder == token || *end < now);
        if free {
            table.claims.insert((tenant, id), (token, until));
        }
        Ok(free)
    }

    async fn release_completion(
        &mut self,
        tenant: TenantId,
        id: MultipartId,
        token: Uuid,
    ) -> Result<(), AppError> {
        let claims = &mut self.state().s3_multipart.claims;
        if claims
            .get(&(tenant, id))
            .is_some_and(|(holder, _)| *holder == token)
        {
            claims.remove(&(tenant, id));
        }
        Ok(())
    }

    async fn expired(
        &mut self,
        before: Timestamp,
        limit: u32,
    ) -> Result<Vec<MultipartUpload>, AppError> {
        let mut expired: Vec<MultipartUpload> = self
            .state()
            .s3_multipart
            .uploads
            .values()
            .filter(|u| u.expires_at < before)
            .cloned()
            .collect();
        expired.sort_by_key(|u| (u.expires_at, u.tenant, u.id));
        expired.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        Ok(expired)
    }

    async fn orphans(&mut self, limit: u32) -> Result<Vec<OrphanedPart>, AppError> {
        let orphans = &self.state().s3_multipart.orphans;
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        Ok(orphans.iter().take(limit).cloned().collect())
    }

    async fn forget_orphans(&mut self, parts: &[OrphanedPart]) -> Result<(), AppError> {
        let orphans = &mut self.state().s3_multipart.orphans;
        for part in parts {
            orphans.remove(part);
        }
        Ok(())
    }
}
