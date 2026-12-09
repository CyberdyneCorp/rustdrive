//! The `site.build` job for the IPFS and Arweave targets (W2-SITES-BUILD, tasks 5.4 and 5.5;
//! decisions C12, C17 to C20 and C27).
//!
//! The confirmed publish queues `site.build` with payload `{"site", "snapshot"}`. This is the
//! one file that opens the decrypting reader for publishing: a job exists only for a snapshot
//! whose `site.publish` confirmation was redeemed by a holder of `drive.site.publish`.
//!
//! A job whose snapshot is no longer the site's current one (a republish superseded it) or
//! whose site was unpublished builds nothing and refunds the snapshot's reservation, if any.
//! Otherwise, outside any transaction:
//!
//! - **IPFS**: the site's IPNS key is generated and sealed on its first build (kept across
//!   republishes) and imported into Kubo as `rd-<site id>`; the snapshot's files become one
//!   UnixFS directory (`add_directory`), which is pinned; the name is published with
//!   `ipfs.ipns_lifetime_hours`. The site then records its root CID and IPNS name and is
//!   `published`; a previous root is unpinned unless another site uses it. With a custom
//!   domain the completion event carries the DNSLink record to create (decision C17).
//! - **Arweave**: every file becomes a plaintext data item with its `Content-Type`, submitted
//!   with the path manifest (`index.html`, SPA fallback) in one submission. The same job kind
//!   then polls the submission (payload `{"site", "snapshot", "poll"}`, every
//!   `arweave.poll_interval_seconds`): at `arweave.confirmations` the reservation is settled
//!   and the site records its manifest ID and is `published`; when nothing is mined within
//!   `arweave.confirm_window_hours` the reservation is refunded and the site `failed`.
//!
//! Content that is shredded or fails its integrity check, or an Arweave snapshot without a
//! root `index.html`, fails the build at once: the site becomes `failed`, the reservation is
//! refunded and an audited `site.publish_failed` names the reason. Adapters see a failing
//! file stream only as a transport error, so the build keeps the first error its plaintext
//! streams hit ([`StreamFailure`]) and classifies that one. Anything else (a node or gateway
//! down, `ipfs.mode` or `arweave.mode` off on this worker) is retried. A gateway that cannot
//! report a submission's status never fails it: the poll is retried with backoff, and only a
//! definite "not mined" past the window refunds the reservation.
//!
//! The wallet pays when `submit_site` returns; the poll job that records the submission is
//! queued right after, in its own transaction. A worker that dies between the two, or a
//! failed enqueue, makes the retried build submit (and pay) again: an accepted risk recorded
//! in design.md.

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use rustdrive_domain::{
    ArweaveId, Blob, Cid, CreditRef, CreditRefKind, EventKind, IpnsName, NewEvent, Site, SiteId,
    SitePath, SiteState, SiteTarget, SnapshotId, TenantId, Timestamp,
};
use serde_json::{Value, json};
use time::OffsetDateTime;
use uuid::Uuid;

use super::ipns;
use crate::content::{ContentKeys, Dek, read_range};
use crate::error::{AppError, ErrorCode};
use crate::jobs::{JobError, JobHandler};
use crate::ports::arweave::{
    DataItem, ItemData, ItemStatus, ManifestOptions, SiteItem, Submission, Tag,
};
use crate::ports::blob_store::{BlobError, ByteStream};
use crate::ports::ipfs::DirectoryEntry;
use crate::ports::job_queue::{Job, NewJob};
use crate::ports::kms::KeyMaterial;
use crate::ports::{BlobStore, Clock, IdGen, IpfsPort, Kms};
use crate::publishing::{PlaintextSource, Publishing};
use crate::uow::{Tx, UnitOfWork};

/// The job kind that builds an IPFS or Arweave site from its snapshot.
pub const KIND: &str = "site.build";

/// The settings of the site jobs (`ipfs.ipns_lifetime_hours` and the `arweave.*` confirmation
/// settings).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SiteBuildSettings {
    pub ipns_lifetime: Duration,
    /// Confirmations at which an Arweave site is published (at least 1).
    pub confirmations: u32,
    /// How long after submission an unmined Arweave site fails.
    pub confirm_window: Duration,
    pub poll_interval: Duration,
}

impl Default for SiteBuildSettings {
    fn default() -> Self {
        Self {
            ipns_lifetime: Duration::from_hours(48),
            confirmations: 10,
            confirm_window: Duration::from_hours(48),
            poll_interval: Duration::from_mins(1),
        }
    }
}

/// What the site jobs and the republish singleton use.
#[derive(Debug, Clone)]
pub struct SiteJobPorts {
    pub uow: Arc<dyn UnitOfWork>,
    pub blobs: Arc<dyn BlobStore>,
    pub keys: ContentKeys,
    pub kms: Arc<dyn Kms>,
    pub clock: Arc<dyn Clock>,
    pub ids: Arc<dyn IdGen>,
    pub publishing: Publishing,
    pub settings: SiteBuildSettings,
}

impl SiteJobPorts {
    /// The site, read in a transaction of its own.
    pub async fn load(&self, tenant: TenantId, id: SiteId) -> Result<Option<Site>, AppError> {
        let mut tx = self.uow.begin().await?;
        let site = tx.sites().get(tenant, id).await?;
        tx.rollback().await?;
        Ok(site)
    }

    /// The site's IPNS key, unsealed (see [`ipns::open_key`]).
    pub async fn open_key(&self, site: &Site) -> Result<KeyMaterial, AppError> {
        let mut tx = self.uow.begin().await?;
        let key = ipns::open_key(&self.keys, tx.tenants(), site).await;
        tx.rollback().await?;
        key
    }

    async fn current(&self, t: &BuildTarget) -> Result<Option<Site>, AppError> {
        Ok(self
            .load(t.tenant, t.site)
            .await?
            .filter(|s| t.is_current(s)))
    }
}

/// The site and snapshot a job builds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BuildTarget {
    tenant: TenantId,
    site: SiteId,
    snapshot: SnapshotId,
}

impl BuildTarget {
    /// The site is still building this snapshot.
    fn is_current(&self, site: &Site) -> bool {
        site.id == self.site
            && site.state == SiteState::Building
            && site.current_snapshot == Some(self.snapshot)
    }

    /// The Arweave reservation the confirmed publish made for this snapshot.
    fn credit_ref(&self) -> CreditRef {
        CreditRef {
            kind: CreditRefKind::Site,
            id: self.snapshot.as_uuid(),
        }
    }
}

/// An Arweave submission being polled.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PollState {
    manifest: ArweaveId,
    bundle_tx: Option<ArweaveId>,
    submitted_at: Timestamp,
}

impl PollState {
    fn parse(value: &Value) -> Option<Self> {
        let manifest = ArweaveId::parse(value["manifest"].as_str()?).ok()?;
        let bundle_tx = match &value["bundleTx"] {
            Value::Null => None,
            other => Some(ArweaveId::parse(other.as_str()?).ok()?),
        };
        let submitted_at =
            OffsetDateTime::from_unix_timestamp(value["submittedAt"].as_i64()?).ok()?;
        Some(Self {
            manifest,
            bundle_tx,
            submitted_at,
        })
    }

    fn to_json(&self) -> Value {
        json!({
            "manifest": self.manifest.as_str(),
            "bundleTx": self.bundle_tx.as_ref().map(ArweaveId::as_str),
            "submittedAt": self.submitted_at.unix_timestamp(),
        })
    }

    /// What `ArweavePort::status` asks about: the bundle, else the manifest item.
    fn submission(&self) -> Submission {
        Submission {
            item_ids: vec![self.manifest.clone()],
            bundle_tx: self.bundle_tx.clone(),
        }
    }
}

/// A `site.build` payload.
fn parse_payload(value: &Value) -> Option<(BuildTarget, Option<PollState>)> {
    let id = |field: &str| value[field].as_str().and_then(|s| Uuid::parse_str(s).ok());
    let target = BuildTarget {
        tenant: TenantId::from_uuid(Uuid::nil()),
        site: SiteId::from_uuid(id("site")?),
        snapshot: SnapshotId::from_uuid(id("snapshot")?),
    };
    let poll = match &value["poll"] {
        Value::Null => None,
        poll => Some(PollState::parse(poll)?),
    };
    Some((target, poll))
}

/// What one poll concluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PollDecision {
    Confirmed,
    /// Nothing was mined within the window.
    Failed,
    Wait,
}

/// Decides from the gateway's answer whether a submission made at `submitted_at` is
/// confirmed, failed or still waiting at `now`. An item mined with fewer confirmations than the
/// threshold is permanent already: it keeps waiting. A gateway that could not answer is no
/// answer: [`BuildJob`] retries the poll instead of asking this.
pub fn decide(
    status: &ItemStatus,
    submitted_at: Timestamp,
    now: Timestamp,
    settings: &SiteBuildSettings,
) -> PollDecision {
    let seen = match status {
        ItemStatus::Confirmed { confirmations } => *confirmations,
        ItemStatus::NotFound | ItemStatus::Pending => 0,
    };
    if seen > 0 && seen >= settings.confirmations {
        PollDecision::Confirmed
    } else if seen == 0 && now >= submitted_at + settings.confirm_window {
        PollDecision::Failed
    } else {
        PollDecision::Wait
    }
}

/// A status query that failed, whatever its cause: retried, never a reason to fail the
/// submission and refund what the wallet may have paid for.
fn gateway_unavailable(err: &AppError) -> AppError {
    AppError::unavailable(format!(
        "the Arweave gateway could not report a site submission: {}",
        err.detail()
    ))
}

/// Failures retrying cannot fix: the build fails at once.
fn is_permanent(err: &AppError) -> bool {
    matches!(
        err.code(),
        ErrorCode::ContentDestroyed
            | ErrorCode::Integrity
            | ErrorCode::InvalidRequest
            | ErrorCode::PayloadTooLarge
            | ErrorCode::EgressBlocked
    )
}

/// The first error the plaintext streams of one build hit. An adapter sees a failing stream
/// only as a [`BlobError::Transport`], which it reports as `unavailable`; the build answers
/// this error instead, so shredded or corrupted content fails rather than retrying forever.
#[derive(Debug, Clone, Default)]
struct StreamFailure(Arc<Mutex<Option<AppError>>>);

impl StreamFailure {
    fn record(&self, err: &AppError) {
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.is_none() {
            *slot = Some(AppError::new(err.code(), err.detail().to_owned()));
        }
    }

    /// The recorded stream error if there is one, else the adapter's `err`.
    fn or(&self, err: AppError) -> AppError {
        let recorded = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        recorded.unwrap_or(err)
    }
}

/// A snapshot file's plaintext: the one [`PlaintextSource`] (decision C27).
struct SnapshotPlaintext {
    blobs: Arc<dyn BlobStore>,
    blob: Blob,
    dek: Arc<Dek>,
    failure: StreamFailure,
}

impl fmt::Debug for SnapshotPlaintext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SnapshotPlaintext")
            .field("blob", &self.blob.id)
            .field("len", &self.blob.size)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl PlaintextSource for SnapshotPlaintext {
    fn len(&self) -> u64 {
        self.blob.size
    }

    async fn open(&self) -> Result<ByteStream, AppError> {
        let range = 0..self.blob.size;
        let plain = read_range(&*self.blobs, &self.blob, &self.dek, range)
            .await
            .inspect_err(|e| self.failure.record(e))?;
        let failure = self.failure.clone();
        let plain = plain.map_err(move |e| {
            failure.record(&e);
            blob_error(&e)
        });
        Ok(plain.boxed())
    }
}

fn blob_error(err: &AppError) -> BlobError {
    BlobError::Transport(err.to_string())
}

/// One file of the snapshot being published.
#[derive(Debug)]
struct PublishedFile {
    path: SitePath,
    mime_type: String,
    source: Arc<SnapshotPlaintext>,
}

impl PublishedFile {
    /// The file as a directory entry, opened only when the adapter reads it.
    fn into_entry(self) -> DirectoryEntry {
        let size = self.source.len();
        let source = self.source;
        let content = stream::once(async move { source.open().await.map_err(|e| blob_error(&e)) })
            .try_flatten()
            .boxed();
        DirectoryEntry {
            path: self.path,
            size,
            content,
        }
    }

    /// The file as a plaintext data item (decision C19).
    fn into_item(self) -> SiteItem {
        SiteItem {
            path: self.path,
            item: DataItem {
                tags: vec![Tag::new("Content-Type", self.mime_type)],
                data: ItemData::Plaintext(self.source),
            },
        }
    }
}

/// The `site.build` handler.
#[derive(Debug)]
pub struct BuildJob {
    ports: Arc<SiteJobPorts>,
}

impl BuildJob {
    pub fn new(ports: Arc<SiteJobPorts>) -> Self {
        Self { ports }
    }

    async fn build(&self, t: &BuildTarget) -> Result<(), AppError> {
        let Some(site) = self.ports.current(t).await? else {
            return self.abandon(t).await;
        };
        match site.target {
            SiteTarget::Ipfs => self.build_ipfs(t, &site).await,
            SiteTarget::Arweave => self.build_arweave(t, &site).await,
            SiteTarget::Rustdrive => Ok(()),
        }
    }

    /// Nothing to build: refunds the snapshot's reservation, if it had one.
    async fn abandon(&self, t: &BuildTarget) -> Result<(), AppError> {
        let now = self.ports.clock.now();
        let mut tx = self.ports.uow.begin().await?;
        tx.credits().refund(t.tenant, t.credit_ref(), now).await?;
        tx.commit().await
    }

    /// The snapshot's files with their keys, read in one transaction. Their streams record
    /// their first error in `failure`.
    async fn published_files(
        &self,
        t: &BuildTarget,
        failure: &StreamFailure,
    ) -> Result<Vec<PublishedFile>, AppError> {
        let mut tx = self.ports.uow.begin().await?;
        let snapshot = tx.site_snapshots().get(t.tenant, t.snapshot).await?;
        let snapshot =
            snapshot.ok_or_else(|| AppError::internal("a site's snapshot is missing"))?;
        let root = SitePath::root();
        let limit = snapshot.file_count.max(1);
        let rows = tx
            .site_snapshots()
            .files_under(t.tenant, t.snapshot, &root, limit)
            .await?;
        let mut files = Vec::with_capacity(rows.len());
        for row in rows {
            let blob = tx.blobs().get(t.tenant, row.blob).await?;
            let blob =
                blob.ok_or_else(|| AppError::internal("a snapshot file's blob is missing"))?;
            let dek = self.ports.keys.dek_for_blob(tx.tenants(), &blob).await?;
            let source = SnapshotPlaintext {
                blobs: self.ports.blobs.clone(),
                blob,
                dek: Arc::new(dek),
                failure: failure.clone(),
            };
            files.push(PublishedFile {
                path: row.path,
                mime_type: row.mime_type,
                source: Arc::new(source),
            });
        }
        tx.rollback().await?;
        Ok(files)
    }

    async fn build_ipfs(&self, t: &BuildTarget, site: &Site) -> Result<(), AppError> {
        let ipfs = self.ports.publishing.ipfs()?.clone();
        let Some(key) = self.ipns_key(t, site).await? else {
            return self.abandon(t).await;
        };
        let name = ipns::key_name(site.id);
        ipfs.import_key(&name, &key).await?;
        let failure = StreamFailure::default();
        let files = self.published_files(t, &failure).await?;
        let entries = files.into_iter().map(PublishedFile::into_entry).collect();
        let root = ipfs
            .add_directory(entries)
            .await
            .map_err(|e| failure.or(e))?;
        ipfs.pin(&root).await?;
        if self.ports.current(t).await?.is_none() {
            return self.discard_root(&*ipfs, t, &root).await;
        }
        let lifetime = self.ports.settings.ipns_lifetime;
        let published = ipfs.name_publish(&name, &root, lifetime).await?;
        self.finish_ipfs(&*ipfs, t, root, published).await
    }

    /// The site's IPNS key: generated and sealed in the site on its first build. `None` when
    /// the site no longer builds this snapshot.
    async fn ipns_key(
        &self,
        t: &BuildTarget,
        site: &Site,
    ) -> Result<Option<KeyMaterial>, AppError> {
        if site.sealed_ipns_key.is_some() {
            return self.ports.open_key(site).await.map(Some);
        }
        let key = ipns::generate_key(&*self.ports.kms).await?;
        let mut tx = self.ports.uow.begin().await?;
        let Some(mut locked) = lock_current(tx.as_mut(), t).await? else {
            tx.rollback().await?;
            return Ok(None);
        };
        if locked.sealed_ipns_key.is_some() {
            tx.rollback().await?;
            return self.ports.open_key(&locked).await.map(Some);
        }
        let (sealed, version) =
            ipns::seal_key(&self.ports.keys, tx.tenants(), (t.tenant, t.site), &key).await?;
        locked.sealed_ipns_key = Some(sealed);
        locked.ipns_kek_version = Some(version);
        tx.sites().update(&locked).await?;
        tx.commit().await?;
        Ok(Some(key))
    }

    /// Records the published root and name; unpins the root it replaces.
    async fn finish_ipfs(
        &self,
        ipfs: &dyn IpfsPort,
        t: &BuildTarget,
        root: Cid,
        name: IpnsName,
    ) -> Result<(), AppError> {
        let mut tx = self.ports.uow.begin().await?;
        let Some(mut site) = lock_current(tx.as_mut(), t).await? else {
            tx.rollback().await?;
            return self.discard_root(ipfs, t, &root).await;
        };
        let previous = site.ipfs_root_cid.replace(root.clone());
        site.ipns_name = Some(name);
        site.state = SiteState::Published;
        tx.sites().update(&site).await?;
        let event = site_event(tx.as_mut(), &site, EventKind::SitePublished).await?;
        let event = event.field("dnslinkRecord", dnslink_record(&site));
        tx.events().append(&event).await?;
        tx.commit().await?;
        match previous.filter(|p| *p != root) {
            Some(previous) => self.release_root(ipfs, &previous, t.site).await,
            None => Ok(()),
        }
    }

    /// The site moved on while this build ran: drop its root (unless the site still serves
    /// it) and, if the site was unpublished meanwhile, make sure the name no longer points at
    /// it.
    async fn discard_root(
        &self,
        ipfs: &dyn IpfsPort,
        t: &BuildTarget,
        root: &Cid,
    ) -> Result<(), AppError> {
        let site = self.ports.load(t.tenant, t.site).await?;
        let serves_root = site
            .as_ref()
            .is_some_and(|s| s.ipfs_root_cid.as_ref() == Some(root));
        if !serves_root {
            self.release_root(ipfs, root, t.site).await?;
        }
        match site {
            Some(site) if site.state == SiteState::Unpublished => {
                ipns::retire(&self.ports, ipfs, &site).await
            }
            _ => Ok(()),
        }
    }

    /// Unpins `root` unless another published site uses it.
    async fn release_root(
        &self,
        ipfs: &dyn IpfsPort,
        root: &Cid,
        site: SiteId,
    ) -> Result<(), AppError> {
        if ipns::root_in_use(&*self.ports.uow, root, site).await? {
            return Ok(());
        }
        ipfs.unpin(root).await
    }

    async fn build_arweave(&self, t: &BuildTarget, site: &Site) -> Result<(), AppError> {
        let arweave = self.ports.publishing.arweave()?.clone();
        let failure = StreamFailure::default();
        let files = self.published_files(t, &failure).await?;
        let index = SitePath::root().index()?;
        if !files.iter().any(|f| f.path == index) {
            return Err(AppError::invalid(
                "an Arweave site needs an index.html at the root of its folder",
            ));
        }
        let items = files.into_iter().map(PublishedFile::into_item).collect();
        let manifest = ManifestOptions {
            index,
            fallback: site.spa_fallback,
        };
        let submitted = arweave
            .submit_site(items, manifest)
            .await
            .map_err(|e| failure.or(e))?;
        let now = self.ports.clock.now();
        let poll = PollState {
            manifest: submitted.manifest_id,
            bundle_tx: submitted.files.bundle_tx,
            submitted_at: now,
        };
        self.enqueue_poll(t, &poll, now).await
    }

    async fn enqueue_poll(
        &self,
        t: &BuildTarget,
        poll: &PollState,
        now: Timestamp,
    ) -> Result<(), AppError> {
        let job = NewJob {
            id: rustdrive_domain::JobId::from_uuid(self.ports.ids.next()),
            tenant: t.tenant,
            kind: KIND.to_owned(),
            payload: json!({
                "site": t.site.to_string(),
                "snapshot": t.snapshot.to_string(),
                "poll": poll.to_json(),
            }),
            run_at: now + self.ports.settings.poll_interval,
            max_attempts: u32::MAX,
            // Each poll queues the next while it still runs.
            dedup_key: None,
        };
        let mut tx = self.ports.uow.begin().await?;
        tx.jobs().enqueue(&job).await?;
        tx.commit().await
    }

    async fn poll(&self, t: &BuildTarget, poll: &PollState) -> Result<(), AppError> {
        let arweave = self.ports.publishing.arweave()?.clone();
        let status = arweave
            .status(&poll.submission())
            .await
            .map_err(|e| gateway_unavailable(&e))?;
        let now = self.ports.clock.now();
        match decide(&status, poll.submitted_at, now, &self.ports.settings) {
            PollDecision::Confirmed => self.confirm_arweave(t, poll, now).await,
            PollDecision::Failed => self.fail(t, "not_confirmed").await,
            PollDecision::Wait => self.enqueue_poll(t, poll, now).await,
        }
    }

    /// Settles the reservation; the site, if it still builds this snapshot, is published.
    async fn confirm_arweave(
        &self,
        t: &BuildTarget,
        poll: &PollState,
        now: Timestamp,
    ) -> Result<(), AppError> {
        let mut tx = self.ports.uow.begin().await?;
        tx.credits().settle(t.tenant, t.credit_ref(), now).await?;
        if let Some(mut site) = lock_current(tx.as_mut(), t).await? {
            site.arweave_manifest_id = Some(poll.manifest.clone());
            site.state = SiteState::Published;
            tx.sites().update(&site).await?;
            let event = site_event(tx.as_mut(), &site, EventKind::SitePublished).await?;
            tx.events().append(&event).await?;
        }
        tx.commit().await
    }

    /// Refunds the reservation; the site, if it still builds this snapshot, is `failed` with an
    /// audited `site.publish_failed` naming `reason`.
    async fn fail(&self, t: &BuildTarget, reason: &str) -> Result<(), AppError> {
        let now = self.ports.clock.now();
        let mut tx = self.ports.uow.begin().await?;
        let refunded = tx.credits().refund(t.tenant, t.credit_ref(), now).await?;
        if let Some(mut site) = lock_current(tx.as_mut(), t).await? {
            site.state = SiteState::Failed;
            tx.sites().update(&site).await?;
            let event = site_event(tx.as_mut(), &site, EventKind::SitePublishFailed).await?;
            let event = event.field("reason", reason).field("refunded", refunded);
            tx.events().append(&event).await?;
        }
        tx.commit().await
    }
}

#[async_trait]
impl JobHandler for BuildJob {
    fn kind(&self) -> &str {
        KIND
    }

    async fn run(&self, job: &Job) -> Result<(), JobError> {
        let (target, poll) = parse_payload(&job.payload)
            .ok_or_else(|| JobError::permanent("the payload names no site and snapshot"))?;
        let t = BuildTarget {
            tenant: job.tenant,
            ..target
        };
        let result = match &poll {
            Some(poll) => self.poll(&t, poll).await,
            None => self.build(&t).await,
        };
        match result {
            Err(e) if is_permanent(&e) => Ok(self.fail(&t, e.code().as_str()).await?),
            other => Ok(other?),
        }
    }
}

/// The site, locked until `tx` ends, if it still builds `t`'s snapshot. The lock is the
/// folder's live-site row lock, which unpublish and republish take too.
async fn lock_current(tx: &mut dyn Tx, t: &BuildTarget) -> Result<Option<Site>, AppError> {
    let Some(site) = tx.sites().get(t.tenant, t.site).await? else {
        return Ok(None);
    };
    let live = tx.sites().live_for_folder(t.tenant, site.folder).await?;
    Ok(live.filter(|s| t.is_current(s)))
}

/// An audited event of `kind` on the site's folder, with what the publish use cases record.
async fn site_event(tx: &mut dyn Tx, site: &Site, kind: EventKind) -> Result<NewEvent, AppError> {
    let folder = tx.tree().get(site.tenant, site.folder).await?;
    let file_count = match site.current_snapshot {
        Some(id) => tx
            .site_snapshots()
            .get(site.tenant, id)
            .await?
            .map_or(0, |s| s.file_count),
        None => 0,
    };
    let event = NewEvent::new(site.tenant, kind, Some(site.published_by.clone()));
    let event = match &folder {
        Some(folder) => event.node(folder),
        None => event.node_id(site.folder),
    };
    Ok(event
        .field("siteId", site.id.to_string())
        .field("snapshotId", site.current_snapshot.map(|s| s.to_string()))
        .field("slug", site.slug.as_str())
        .field("target", site.target.as_str())
        .field("state", site.state.as_str())
        .field("fileCount", file_count)
        .field("url", public_url(site))
        .field("built", true)
        .audited())
}

/// Where a built IPFS or Arweave site is reachable: its custom domain, `ipns://<name>` or
/// `ar://<manifest>`.
fn public_url(site: &Site) -> String {
    let url = match site.target {
        SiteTarget::Ipfs => site
            .custom_domain
            .as_ref()
            .map(|d| format!("https://{d}"))
            .or_else(|| {
                site.ipns_name
                    .as_ref()
                    .map(|n| format!("ipns://{}", n.as_str()))
            }),
        SiteTarget::Arweave => site
            .arweave_manifest_id
            .as_ref()
            .map(|id| format!("ar://{}", id.as_str())),
        SiteTarget::Rustdrive => None,
    };
    url.unwrap_or_default()
}

/// The DNSLink TXT record an IPFS site with a custom domain needs (decision C17).
pub fn dnslink_record(site: &Site) -> Option<String> {
    let domain = site.custom_domain.as_ref()?;
    let name = site.ipns_name.as_ref()?;
    Some(format!(
        "_dnslink.{domain} TXT \"dnslink=/ipns/{}\"",
        name.as_str()
    ))
}

#[cfg(test)]
#[path = "build_tests/mod.rs"]
mod tests;
