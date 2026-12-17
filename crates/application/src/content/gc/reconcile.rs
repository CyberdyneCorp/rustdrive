//! The `blob.reconcile` singleton (streams.md S9 (4)): compares the blob store with the rows.
//!
//! For each tenant it lists `t/{short}/` and `staging/{short}/` page by page. A blob object no
//! active row names, or a staging object, is an orphan candidate; it is an orphan unless a row
//! of any state, an upload or a staged S3 part names it (an upload also names the
//! `t/{short}/u{token}` copy of its staging object). Orphans are recorded in
//! `blob_orphan_sightings` and deleted, under the object-key lock and after checking again,
//! once they were first seen a grace period ago. An active blob whose object is neither listed
//! nor found by a `head` is reported as missing and left alone. A dry run records sightings
//! (they only start the clock) but deletes nothing.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{TenantId, Timestamp};

use super::report::{PassEnd, clear_reconcile_gauges, record_orphan_deleted};
use super::{GcDeps, GcMode, MissingObject, ReconcileReport};
use crate::content::naming::{BLOB_PREFIX, STAGING_PREFIX, staging_key, upload_blob_key};
use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::blob_repo::{GcTenant, KeyRange, KeyedBlob};
use crate::ports::blob_store::BlobError;
use crate::ports::singleton_lock::SingletonGuard;
use crate::retention::AutomaticDeletion;

/// Pause between two passes (streams.md S8).
const INTERVAL: Duration = Duration::from_hours(6);

/// The `blob.reconcile` singleton.
#[derive(Debug)]
pub struct BlobReconcile {
    deps: GcDeps,
    automatic: Option<Arc<AutomaticDeletion>>,
}

/// One listed page: its keys and the active rows in the same key range.
struct Page<'a> {
    tenant: TenantId,
    keys: Vec<String>,
    rows: &'a [KeyedBlob],
}

impl BlobReconcile {
    /// The singleton's lock name.
    pub const NAME: &'static str = "blob.reconcile";

    pub fn new(deps: GcDeps) -> Self {
        Self {
            deps,
            automatic: None,
        }
    }

    /// Runs dry while `automatic` is stopped. Every worker sets it.
    #[must_use]
    pub fn with_automatic(mut self, automatic: Arc<AutomaticDeletion>) -> Self {
        self.automatic = Some(automatic);
        self
    }

    /// One pass over every tenant.
    pub async fn run_once(&self) -> Result<ReconcileReport, AppError> {
        self.pass(None).await
    }

    /// Walks every tenant and records how the walk ended.
    async fn pass(
        &self,
        guard: Option<&mut dyn SingletonGuard>,
    ) -> Result<ReconcileReport, AppError> {
        if self.deps.settings.mode == GcMode::Off {
            return Ok(ReconcileReport::default());
        }
        let automatic = self.automatic.as_ref();
        let mut report = ReconcileReport {
            dry_run: self.deps.for_pass(automatic, Self::NAME).await?.dry_run(),
            ..ReconcileReport::default()
        };
        let walked = self.tenants(guard, &mut report).await;
        report.record(PassEnd::of(&walked));
        walked.map(|_| report)
    }

    /// `true` once every tenant is walked; `false` when it stopped between tenants because
    /// `guard` reported the lock lost.
    async fn tenants(
        &self,
        mut guard: Option<&mut dyn SingletonGuard>,
        report: &mut ReconcileReport,
    ) -> Result<bool, AppError> {
        let tenants = self.deps.uow.begin().await?.blobs().gc_tenants().await?;
        for tenant in &tenants {
            self.tenant(tenant, report).await?;
            if let Some(guard) = guard.as_deref_mut()
                && !guard.still_held().await
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Walks the tenant's blob and staging prefixes, then forgets sightings this walk did not
    /// refresh (those objects are gone or named again).
    async fn tenant(
        &self,
        tenant: &GcTenant,
        report: &mut ReconcileReport,
    ) -> Result<(), AppError> {
        let now = self.deps.clock.now();
        let blobs = format!("{BLOB_PREFIX}{}/", tenant.short_id);
        let staging = format!("{STAGING_PREFIX}{}/", tenant.short_id);
        self.walk(tenant.id, &blobs, true, now, report).await?;
        self.walk(tenant.id, &staging, false, now, report).await?;
        let mut tx = self.deps.uow.begin().await?;
        tx.blobs().prune_orphan_sightings(tenant.id, now).await?;
        tx.commit().await
    }

    /// Lists `prefix` page by page; with `rows`, compares each page with the active rows in
    /// the same key range.
    async fn walk(
        &self,
        tenant: TenantId,
        prefix: &str,
        rows: bool,
        now: Timestamp,
        report: &mut ReconcileReport,
    ) -> Result<(), AppError> {
        let mut token = None;
        let mut after: Option<String> = None;
        loop {
            let page = self
                .deps
                .store
                .list_prefix(prefix, token, self.deps.settings.batch.get());
            let page = page.await?;
            let keys: Vec<String> = page.objects.into_iter().map(|o| o.key).collect();
            if keys.is_empty() && page.next.is_some() {
                token = page.next;
                continue;
            }
            let upto = page.next.as_ref().and(keys.last());
            let range = KeyRange {
                prefix,
                after: after.as_deref(),
                upto: upto.map(String::as_str),
            };
            let active = if rows {
                self.active_rows(tenant, range).await?
            } else {
                Vec::new()
            };
            report.objects += keys.len() as u64;
            after = keys.last().cloned().or(after);
            let listed = Page {
                tenant,
                keys,
                rows: &active,
            };
            self.compare(listed, now, report).await?;
            token = page.next;
            if token.is_none() {
                return Ok(());
            }
        }
    }

    /// Every active row of the tenant in `range`, in batches.
    async fn active_rows(
        &self,
        tenant: TenantId,
        range: KeyRange<'_>,
    ) -> Result<Vec<KeyedBlob>, AppError> {
        let batch = self.deps.settings.batch.get();
        let mut rows: Vec<KeyedBlob> = Vec::new();
        let mut tx = self.deps.uow.begin().await?;
        loop {
            let after = rows.last().map(|r| r.object_key.as_str()).or(range.after);
            let next = KeyRange { after, ..range };
            let found = tx.blobs().active_keys(tenant, next, batch).await?;
            let done = found.len() < usize::from(batch);
            rows.extend(found);
            if done {
                return Ok(rows);
            }
        }
    }

    /// Reports the page's active rows with no object, and handles the objects no active row
    /// names.
    async fn compare(
        &self,
        page: Page<'_>,
        now: Timestamp,
        report: &mut ReconcileReport,
    ) -> Result<(), AppError> {
        let listed: HashSet<&str> = page.keys.iter().map(String::as_str).collect();
        let unlisted = page
            .rows
            .iter()
            .filter(|r| !listed.contains(r.object_key.as_str()));
        for row in unlisted {
            if self.object_missing(&row.object_key).await? {
                report.missing.push(MissingObject {
                    tenant: page.tenant,
                    blob: row.id,
                    object_key: row.object_key.clone(),
                });
            }
        }
        let named: HashSet<&str> = page.rows.iter().map(|r| r.object_key.as_str()).collect();
        let candidates: Vec<String> = page
            .keys
            .iter()
            .filter(|k| !named.contains(k.as_str()))
            .cloned()
            .collect();
        self.orphans(page.tenant, &candidates, now, report).await
    }

    /// Whether the object of an active row the listing did not show is really missing. The
    /// page is listed before its rows are read, and every new blob copies its object before
    /// its row commits, so a blob created in between is unlisted yet stored: only a `head`
    /// answering not-found makes it missing.
    async fn object_missing(&self, key: &str) -> Result<bool, AppError> {
        match self.deps.store.head(key).await {
            Ok(_) => Ok(false),
            Err(BlobError::NotFound) => Ok(true),
            Err(err) => Err(err.into()),
        }
    }

    /// Sights the candidates nothing names and deletes those first seen a grace period ago.
    async fn orphans(
        &self,
        tenant: TenantId,
        candidates: &[String],
        now: Timestamp,
        report: &mut ReconcileReport,
    ) -> Result<(), AppError> {
        if candidates.is_empty() {
            return Ok(());
        }
        let mut tx = self.deps.uow.begin().await?;
        let orphans = unnamed(tx.as_mut(), tenant, candidates).await?;
        let seen = tx.blobs().sight_orphans(tenant, &orphans, now).await?;
        tx.commit().await?;
        report.orphans_seen += orphans.len() as u64;
        let cutoff = self.deps.cutoff(now);
        for (key, _) in seen.into_iter().filter(|(_, first)| *first <= cutoff) {
            if report.dry_run {
                report.would_delete.push((tenant, key));
            } else if self.delete_orphan(tenant, &key).await? {
                report.orphans_deleted += 1;
                record_orphan_deleted();
            }
        }
        Ok(())
    }

    /// Deletes an orphan after checking again under the object-key lock that nothing names it.
    /// `false` if something does now.
    async fn delete_orphan(&self, tenant: TenantId, key: &str) -> Result<bool, AppError> {
        let mut tx = self.deps.uow.begin().await?;
        tx.blobs().lock_object_key(tenant, key).await?;
        let keys = [key.to_owned()];
        let orphan = !unnamed(tx.as_mut(), tenant, &keys).await?.is_empty();
        if orphan {
            self.deps.store.delete(key).await?;
        }
        tx.blobs().forget_orphan(tenant, key).await?;
        tx.commit().await?;
        Ok(orphan)
    }
}

#[async_trait]
impl SingletonTask for BlobReconcile {
    fn name(&self) -> &'static str {
        Self::NAME
    }

    fn interval(&self) -> Duration {
        INTERVAL
    }

    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        self.pass(Some(guard)).await.map(drop)
    }

    /// Giving the lock up clears the missing-object gauge, which only the holder updates.
    fn lock_changed(&self, held: bool) {
        if !held {
            clear_reconcile_gauges();
        }
    }
}

/// The keys of `candidates` that nothing in the database names.
async fn unnamed(
    tx: &mut dyn crate::uow::Tx,
    tenant: TenantId,
    candidates: &[String],
) -> Result<Vec<String>, AppError> {
    let mut lookups = candidates.to_vec();
    lookups.extend(candidates.iter().filter_map(|k| upload_staging_key(k)));
    let named = tx.blobs().referenced_keys(tenant, &lookups).await?;
    let is_named = |key: &String| {
        named.contains(key) || upload_staging_key(key).is_some_and(|s| named.contains(&s))
    };
    Ok(candidates
        .iter()
        .filter(|k| !is_named(k))
        .cloned()
        .collect())
}

/// The staging key of the upload whose content copy is `key` (`t/{short}/u{token}`), the
/// inverse of [`upload_blob_key`].
fn upload_staging_key(key: &str) -> Option<String> {
    let (short_id, name) = key.strip_prefix(BLOB_PREFIX)?.split_once('/')?;
    let token = name
        .strip_prefix('u')
        .filter(|t| !t.is_empty() && !t.contains('/'))?;
    let staging = staging_key(short_id, token);
    (upload_blob_key(&staging).as_deref() == Some(key)).then_some(staging)
}

#[cfg(test)]
mod tests {
    use super::upload_staging_key;

    #[test]
    fn an_upload_copy_maps_back_to_its_staging_key() {
        assert_eq!(
            upload_staging_key("t/abc/u0193-upload").as_deref(),
            Some("staging/abc/0193-upload")
        );
        assert_eq!(upload_staging_key("t/abc/0f0f"), None);
        assert_eq!(upload_staging_key("t/abc/u"), None);
        assert_eq!(upload_staging_key("t/abc/u1/2"), None);
        assert_eq!(upload_staging_key("staging/abc/u1"), None);
    }
}
