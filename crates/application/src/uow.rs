//! Unit of work: one database transaction that gives access to every transactional repository.
//!
//! A use case begins a [`Tx`], reads and writes through its repositories, appends its event and
//! enqueues follow-up jobs, then commits. Everything commits together or nothing does: an
//! upload's commit (blob reference, version, node, event, jobs) is one transaction. Dropping a
//! `Tx` without committing rolls it back.
//!
//! ```ignore
//! let mut tx = services.uow.begin().await?;
//! tx.tree().insert(&node).await?;
//! tx.events().append(&event).await?;
//! tx.commit().await?;
//! ```
//!
//! The isolation level is READ COMMITTED; use cases lock what they modify
//! (`get_for_update`) and rely on unique indexes for races between inserts. Do not begin a
//! second transaction while holding one, and do not call service ports that wait on other
//! transactions (e.g. `AuthzPort`) while holding one: check access first, then begin.

use std::fmt;

use async_trait::async_trait;
use rustdrive_domain::TenantId;

use crate::error::AppError;
use crate::ports::{AiConsentRepo, AiUsageRepo, InsightRepo};
use crate::ports::{
    AnchoringSettingsRepo, ArweaveArchiveRepo, AuditAnchorRepo, ConfirmationTokenRepo, CreditsRepo,
    IpfsPinRepo, RemotePinningSettingsRepo, SiteRepo, SiteSnapshotRepo,
};
use crate::ports::{
    AnnotationRepo, BlobRepo, CommentRepo, DriveRepo, EventReader, EventWriter, FileRequestRepo,
    GroupRepo, IdempotencyStore, JobQueue, LabelRepo, MemberDirectory, MetadataRepo,
    MetadataSchemaRepo, PermissionRepo, RebacBackfillRepo, RelationshipOutbox, ShareIndex,
    ShareLinkRepo, StarRepo, TenantRepo, TreeRepo, UploadRepo, VersionHistory, VersionWriter,
};
use crate::ports::{BucketAliasRepo, CredentialStore, DavLockRepo, MultipartRepo, ObjectKeyIndex};
use crate::ports::{
    EgressSettingsRepo, HookBindingRepo, HookComponentRepo, HookRunRepo, WebhookDeliveryRepo,
    WebhookRepo,
};
use crate::ports::{LegalHoldRepo, RetentionDue, RetentionRepo, ThumbnailRepo};
use crate::ports::{QuotaRepo, UsageRepo, UsageReports, UsageSnapshotRepo};

#[async_trait]
pub trait UnitOfWork: Send + Sync + fmt::Debug {
    /// Begins a transaction.
    async fn begin(&self) -> Result<Box<dyn Tx>, AppError>;

    /// Begins a transaction for pure reads, which may run on a read replica (phase 7, S7).
    /// The default runs it on the primary through [`UnitOfWork::begin`], which satisfies every
    /// [`ReadConsistency`]; only an adapter with a replica pool overrides it.
    async fn begin_read(&self, consistency: ReadConsistency) -> Result<Box<dyn ReadTx>, AppError> {
        let _ = consistency;
        Ok(Box::new(PrimaryRead::new(self.begin().await?)))
    }
}

/// An open transaction. Each accessor returns a repository bound to it.
#[async_trait]
pub trait Tx: Send {
    fn tenants(&mut self) -> &mut dyn TenantRepo;
    fn drives(&mut self) -> &mut dyn DriveRepo;
    fn tree(&mut self) -> &mut dyn TreeRepo;
    fn stars(&mut self) -> &mut dyn StarRepo;
    fn versions(&mut self) -> &mut dyn VersionWriter;
    fn version_history(&mut self) -> &mut dyn VersionHistory;
    fn blobs(&mut self) -> &mut dyn BlobRepo;
    fn uploads(&mut self) -> &mut dyn UploadRepo;
    fn events(&mut self) -> &mut dyn EventWriter;
    fn event_reader(&mut self) -> &mut dyn EventReader;
    fn jobs(&mut self) -> &mut dyn JobQueue;
    fn idempotency(&mut self) -> &mut dyn IdempotencyStore;
    /// Progress and page reads of the one-off `rebac_backfill` job.
    fn rebac_backfill(&mut self) -> &mut dyn RebacBackfillRepo;
    /// Groups and their members (decision B5).
    fn groups(&mut self) -> &mut dyn GroupRepo;
    /// The users who signed in to each tenant.
    fn members(&mut self) -> &mut dyn MemberDirectory;

    /// Relationship writes waiting for delivery to the `ReBAC` graph.
    fn outbox(&mut self) -> &mut dyn RelationshipOutbox;
    /// Direct grants on nodes.
    fn permissions(&mut self) -> &mut dyn PermissionRepo;
    /// The shared-with-me projection.
    fn share_index(&mut self) -> &mut dyn ShareIndex;
    fn share_links(&mut self) -> &mut dyn ShareLinkRepo;
    fn file_requests(&mut self) -> &mut dyn FileRequestRepo;

    /// Namespaced metadata documents.
    fn metadata(&mut self) -> &mut dyn MetadataRepo;
    /// Registered JSON Schemas.
    fn metadata_schemas(&mut self) -> &mut dyn MetadataSchemaRepo;
    /// The label catalog and the labels on nodes.
    fn labels(&mut self) -> &mut dyn LabelRepo;
    fn annotations(&mut self) -> &mut dyn AnnotationRepo;
    /// Comments and their mentions.
    fn comments(&mut self) -> &mut dyn CommentRepo;

    /// Access keys and app passwords.
    fn credentials(&mut self) -> &mut dyn CredentialStore;
    /// S3 bucket aliases.
    fn bucket_aliases(&mut self) -> &mut dyn BucketAliasRepo;
    /// WebDAV locks.
    fn dav_locks(&mut self) -> &mut dyn DavLockRepo;
    /// S3 multipart uploads and their staged parts.
    fn s3_multipart(&mut self) -> &mut dyn MultipartRepo;
    /// Key-order listing for S3.
    fn object_keys(&mut self) -> &mut dyn ObjectKeyIndex;

    // Phase 5.
    /// Webhook subscriptions.
    fn webhooks(&mut self) -> &mut dyn WebhookRepo;
    /// Webhook deliveries, their attempts and the dispatcher's position.
    fn webhook_deliveries(&mut self) -> &mut dyn WebhookDeliveryRepo;
    /// Uploaded hook components and their WebAssembly.
    fn hook_components(&mut self) -> &mut dyn HookComponentRepo;
    /// Hook bindings.
    fn hook_bindings(&mut self) -> &mut dyn HookBindingRepo;
    /// The record of hook runs.
    fn hook_runs(&mut self) -> &mut dyn HookRunRepo;
    /// Per-tenant egress allowlists.
    fn egress_settings(&mut self) -> &mut dyn EgressSettingsRepo;

    // Phase 6 (decision C22).
    /// Confirmation tokens of permanent or public actions (C8).
    fn confirmation_tokens(&mut self) -> &mut dyn ConfirmationTokenRepo;
    /// Per-file-version IPFS pins (C2).
    fn ipfs_pins(&mut self) -> &mut dyn IpfsPinRepo;
    /// A tenant's remote Pinning Service API settings.
    fn remote_pinning_settings(&mut self) -> &mut dyn RemotePinningSettingsRepo;
    /// Per-file-version Arweave archives (C10).
    fn arweave_archives(&mut self) -> &mut dyn ArweaveArchiveRepo;
    /// Tenant credits and their ledger, in winston (C12).
    fn credits(&mut self) -> &mut dyn CreditsRepo;
    /// A tenant's checkpoint-anchoring setting (C13).
    fn anchoring_settings(&mut self) -> &mut dyn AnchoringSettingsRepo;
    /// Anchors of signed audit checkpoints (C13).
    fn audit_anchors(&mut self) -> &mut dyn AuditAnchorRepo;
    /// Published sites (C15).
    fn sites(&mut self) -> &mut dyn SiteRepo;
    /// Immutable site snapshots and their files (C15).
    fn site_snapshots(&mut self) -> &mut dyn SiteSnapshotRepo;

    // Quotas and usage metering (Q9).
    /// The tenant's and its users' usage counters; written only through [`crate::quota`].
    fn usage(&mut self) -> &mut dyn UsageRepo;
    /// The tenant's plan cache and override, and the users' caps.
    fn quotas(&mut self) -> &mut dyn QuotaRepo;
    /// What the usage endpoints read: users' figures, plan sync state, daily snapshots.
    fn usage_reports(&mut self) -> &mut dyn UsageReports;

    /// The daily usage snapshots (Q17), written by the `usage.reconcile` singleton.
    fn usage_snapshots(&mut self) -> &mut dyn UsageSnapshotRepo;

    // Retention and legal hold.
    /// Retention policies, the deletion lock and what is preserved.
    fn retention(&mut self) -> &mut dyn RetentionRepo;
    /// What the retention policies let the background jobs delete.
    fn retention_due(&mut self) -> &mut dyn RetentionDue;
    /// Legal holds and their targets.
    fn legal_holds(&mut self) -> &mut dyn LegalHoldRepo;

    // Thumbnails.
    /// What is known about each content's thumbnail.
    fn thumbnails(&mut self) -> &mut dyn ThumbnailRepo;

    // AI insights.
    /// What is known about each content's insights.
    fn insights(&mut self) -> &mut dyn InsightRepo;
    /// The tenants' consent to sending files to the model gateway.
    fn ai_consent(&mut self) -> &mut dyn AiConsentRepo;
    /// Files and tokens sent per tenant and day.
    fn ai_usage(&mut self) -> &mut dyn AiUsageRepo;

    /// The adapter's own transaction, for adapter code a use case hands this transaction to
    /// (the Postgres `BlobHolds` of phase 7, S11, queries the phase-6 tables in the GC's claim
    /// transaction). `None` unless the adapter offers it.
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        None
    }

    /// The tenant gate of shard-bound work (phase 8, T5): whether this transaction may change
    /// `tenant`'s rows and objects. Shard-bound work (a singleton, the webhook dispatcher) that
    /// listed a tenant in one transaction calls it first in the transaction that writes, and
    /// skips the tenant on `false`: the shard does not hold it, or it is `fenced` and the
    /// caller is not a drain task (`allow_fenced`). On `true` a move's fence waits for this
    /// transaction to end. Request transactions are gated when they begin and need not call it.
    async fn gate_tenant(&mut self, tenant: TenantId, allow_fenced: bool)
    -> Result<bool, AppError>;

    /// Commits. On error nothing was written.
    async fn commit(self: Box<Self>) -> Result<(), AppError>;

    /// Rolls back explicitly (dropping the transaction does the same).
    async fn rollback(self: Box<Self>) -> Result<(), AppError>;
}

// Phase 7 (streams.md S7): reads that may run on a replica. Only pure reads (listings and
// metadata reads) use them; writes and authorization-critical reads stay on `begin`.

/// How fresh a read transaction must be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadConsistency {
    /// On the primary.
    Primary,
    /// A replica, however far behind: the caller sent no consistency token.
    Eventual,
    /// A replica that has replayed at least this WAL position (the caller's token), else the
    /// primary once `database.replica_max_wait_ms` has passed.
    AtLeast(WalPosition),
}

/// A `PostgreSQL` WAL position (`pg_lsn`): the `X-Rustdrive-Consistency` token a write returns.
/// Written as Postgres writes it, two hexadecimal halves separated by `/` (`16/B374D848`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WalPosition(u64);

impl WalPosition {
    pub const fn new(position: u64) -> Self {
        Self(position)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for WalPosition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:X}/{:X}", self.0 >> 32, self.0 & 0xFFFF_FFFF)
    }
}

/// A consistency token that is not a WAL position.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("a consistency token is two hexadecimal numbers of at most 8 digits separated by '/'")]
pub struct InvalidWalPosition;

impl std::str::FromStr for WalPosition {
    type Err = InvalidWalPosition;

    fn from_str(token: &str) -> Result<Self, Self::Err> {
        let (high, low) = token.split_once('/').ok_or(InvalidWalPosition)?;
        Ok(Self(
            (u64::from(wal_half(high)?) << 32) | u64::from(wal_half(low)?),
        ))
    }
}

/// One half of a WAL position: 1 to 8 hexadecimal digits, no sign.
fn wal_half(part: &str) -> Result<u32, InvalidWalPosition> {
    let digits = (1..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_hexdigit());
    if !digits {
        return Err(InvalidWalPosition);
    }
    u32::from_str_radix(part, 16).map_err(|_| InvalidWalPosition)
}

/// Where a read transaction runs: the `target` label of `rustdrive_replica_reads_total`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadTarget {
    Primary,
    Replica,
}

impl ReadTarget {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::Replica => "replica",
        }
    }
}

/// An open read transaction.
///
/// ```ignore
/// let mut read = services.uow.begin_read(consistency).await?;
/// let tenant = read.repos().tenants().get(tenant_id).await?;
/// read.finish().await?;
/// ```
#[async_trait]
pub trait ReadTx: Send {
    /// The repositories, bound to this transaction. Read only: on a replica the session is
    /// read-only and a write fails.
    fn repos(&mut self) -> &mut dyn Tx;

    /// Where the transaction runs.
    fn target(&self) -> ReadTarget;

    /// Ends the transaction (dropping it does the same). Nothing was written, so it rolls back.
    async fn finish(self: Box<Self>) -> Result<(), AppError>;
}

/// A read transaction on the primary: the default [`UnitOfWork::begin_read`], and the fallback
/// of a replica-aware adapter when the replica lags behind the caller's token.
pub struct PrimaryRead {
    tx: Box<dyn Tx>,
}

impl PrimaryRead {
    pub fn new(tx: Box<dyn Tx>) -> Self {
        Self { tx }
    }
}

impl fmt::Debug for PrimaryRead {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PrimaryRead").finish_non_exhaustive()
    }
}

#[async_trait]
impl ReadTx for PrimaryRead {
    fn repos(&mut self) -> &mut dyn Tx {
        self.tx.as_mut()
    }

    fn target(&self) -> ReadTarget {
        ReadTarget::Primary
    }

    async fn finish(self: Box<Self>) -> Result<(), AppError> {
        self.tx.rollback().await
    }
}

#[cfg(test)]
mod read_tests {
    use std::sync::Arc;

    use rustdrive_domain::TenantId;
    use uuid::Uuid;

    use super::*;
    use crate::fakes::{FakeClock, FakeUnitOfWork};

    #[tokio::test]
    async fn the_default_read_transaction_runs_on_the_primary_for_every_consistency() {
        let uow = FakeUnitOfWork::new(Arc::new(FakeClock::default()));
        let tenant = TenantId::from_uuid(Uuid::from_u128(7));
        for consistency in [
            ReadConsistency::Primary,
            ReadConsistency::Eventual,
            ReadConsistency::AtLeast(WalPosition::new(42)),
        ] {
            let mut read = uow.begin_read(consistency).await.unwrap();
            assert_eq!(read.target(), ReadTarget::Primary);
            assert_eq!(read.target().as_str(), "primary");
            assert!(read.repos().tenants().get(tenant).await.unwrap().is_none());
            read.finish().await.unwrap();
        }
    }

    #[test]
    fn wal_positions_read_and_write_the_postgres_form() {
        let position: WalPosition = "16/B374D848".parse().unwrap();
        assert_eq!(position.get(), 0x16_B374_D848);
        assert_eq!(position.to_string(), "16/B374D848");
        assert_eq!("0/0".parse::<WalPosition>().unwrap(), WalPosition::new(0));
        assert_eq!("a/ff".parse::<WalPosition>().unwrap().to_string(), "A/FF");
        let max = WalPosition::new(u64::MAX);
        assert_eq!(max.to_string().parse::<WalPosition>().unwrap(), max);
        assert!(WalPosition::new(u64::from(u32::MAX)) < "1/0".parse().unwrap());
    }

    #[test]
    fn malformed_wal_positions_are_refused() {
        let tokens = [
            "",
            "16",
            "/1",
            "1/",
            "1/2/3",
            "g/1",
            "+1/1",
            "123456789/0",
            "1 /2",
            "1/-2",
        ];
        for token in tokens {
            assert_eq!(
                token.parse::<WalPosition>(),
                Err(InvalidWalPosition),
                "{token:?}"
            );
        }
    }
}
