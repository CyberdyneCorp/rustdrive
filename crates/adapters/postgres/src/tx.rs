//! [`UnitOfWork`] over one Postgres transaction.
//!
//! [`PgTx`] implements every transactional repository port, one `impl` block per file
//! (`nodes.rs` holds `impl TreeRepo for PgTx`, and so on), so each accessor returns the
//! transaction itself. Dropping a `PgTx` without committing rolls it back (sqlx issues the
//! ROLLBACK when the connection returns to the pool).
//!
//! With an [`EventBus`], a transaction that appended events publishes the highest `seq` it
//! wrote once it has committed (decision B4); a failed publish only loses the wake-up.
//!
//! [`PgTenantUnitOfWork`] binds a shard's transactions to one tenant (phase 8, decision T5):
//! each enters the shard's tenant gate, `rustdrive_enter_tenant` (migration 1106), sent with its
//! `BEGIN` in one round trip. The shard refuses a tenant it does not hold (`tenant_not_here`,
//! which the router retries once) and makes a fenced tenant's transactions read-only, so their
//! first write fails with `tenant_moving`.

use std::sync::Arc;

use async_trait::async_trait;
use rustdrive_application::ports::{
    AnnotationRepo, BlobRepo, BucketAliasRepo, CommentRepo, DavLockRepo, DriveRepo, EventBus,
    EventReader, EventWriter, FileRequestRepo, GroupRepo, IdempotencyStore, JobQueue, LabelRepo,
    MemberDirectory, MetadataRepo, MetadataSchemaRepo, ObjectKeyIndex, PermissionRepo,
    RebacBackfillRepo, RelationshipOutbox, ShareIndex, ShareLinkRepo, StarRepo, TenantRepo,
    TreeRepo, UploadRepo, VersionHistory, VersionWriter,
};
use rustdrive_application::tenancy::TenantBinding;
use rustdrive_application::{
    AppError, ErrorCode, PrimaryRead, ReadConsistency, ReadTarget, ReadTx, Tx, UnitOfWork,
};
use rustdrive_domain::shard::{PlacementEpoch, ShardId};
use rustdrive_domain::{EventSeq, TenantId};
use sqlx::{AssertSqlSafe, PgConnection, PgPool, Postgres, Transaction};
use tracing::Instrument;

use crate::Database;
use crate::db::{IdentityCheck, refusal};
use crate::error::db_err;
use crate::replica::{self, ReplicaPool};

/// Begins transactions on the shared pool, and read transactions on the database's replica
/// pool when it has one (phase 7, decision S7).
#[derive(Debug, Clone)]
pub struct PgUnitOfWork {
    pool: PgPool,
    replica: Option<ReplicaPool>,
    bus: Option<Arc<dyn EventBus>>,
    /// The pool's shard identity check (phase 8, T13): while the database is known to be
    /// another shard's, transactions fail fast with `shard_unavailable`.
    identity: Option<Arc<IdentityCheck>>,
    /// The database's shard, as the replica read counter's `shard` label (T22).
    shard: ShardId,
}

impl PgUnitOfWork {
    pub fn new(db: &Database) -> Self {
        Self {
            pool: db.pool().clone(),
            replica: db.replica().cloned(),
            bus: None,
            identity: db.identity_check(),
            shard: db.shard().clone(),
        }
    }

    /// The shard this unit of work's database is.
    pub(crate) fn shard(&self) -> &ShardId {
        &self.shard
    }

    /// Publishes committed events on `bus`.
    #[must_use]
    pub fn with_bus(mut self, bus: Arc<dyn EventBus>) -> Self {
        self.bus = Some(bus);
        self
    }

    /// This shard's transactions for `tenant` at placement `epoch` (phase 8, decision T5), each
    /// behind the shard's tenant gate: the router's binding of a tenant to its shard.
    pub fn for_tenant(&self, tenant: TenantId, epoch: PlacementEpoch) -> Arc<dyn UnitOfWork> {
        Arc::new(PgTenantUnitOfWork {
            shard: self.clone(),
            tenant,
            epoch,
        })
    }

    /// A transaction begun with `statement`, or a plain `BEGIN`.
    async fn open(&self, statement: Option<String>) -> Result<PgTx, AppError> {
        if let Some(refused) = self.identity.as_deref().and_then(refusal) {
            return Err(refused);
        }
        let tx = match statement {
            None => self.pool.begin().await,
            Some(statement) => self.pool.begin_with(AssertSqlSafe(statement)).await,
        };
        Ok(PgTx {
            tx: tx.map_err(db_err)?,
            bus: self.bus.clone(),
            last_event: None,
        })
    }
}

impl TenantBinding for PgUnitOfWork {
    fn bind(&self, tenant: TenantId, epoch: PlacementEpoch) -> Arc<dyn UnitOfWork> {
        self.for_tenant(tenant, epoch)
    }
}

#[async_trait]
impl UnitOfWork for PgUnitOfWork {
    async fn begin(&self) -> Result<Box<dyn Tx>, AppError> {
        Ok(Box::new(self.open(None).await?))
    }

    async fn begin_read(&self, consistency: ReadConsistency) -> Result<Box<dyn ReadTx>, AppError> {
        match &self.replica {
            Some(pool) => replica::begin_read(self, pool, consistency).await,
            None => Ok(Box::new(PrimaryRead::new(self.begin().await?))),
        }
    }
}

/// A shard's transactions for one tenant at one placement epoch: each enters the tenant gate
/// right after `BEGIN` (phase 8, decision T5). Built by [`PgUnitOfWork::for_tenant`].
#[derive(Debug, Clone)]
pub struct PgTenantUnitOfWork {
    shard: PgUnitOfWork,
    tenant: TenantId,
    epoch: PlacementEpoch,
}

impl PgTenantUnitOfWork {
    /// `BEGIN` and the gate as one simple query: one round trip, as a plain `BEGIN` takes.
    /// The tenant ID is a UUID and the epoch an integer, so both are safe to interpolate.
    fn begin_statement(&self) -> String {
        format!(
            "BEGIN; SELECT rustdrive_enter_tenant('{}'::uuid, {})",
            self.tenant.as_uuid(),
            self.epoch.0
        )
    }

    /// Enters the gate in a transaction begun without it: a replica's, or the primary's that a
    /// replica read fell back to.
    async fn enter(&self, tx: &mut dyn Tx) -> Result<(), AppError> {
        sqlx::query("SELECT rustdrive_enter_tenant($1, $2)")
            .bind(self.tenant.as_uuid())
            .bind(self.epoch.0)
            .execute(pg_tx(tx)?.conn())
            .await
            .map_err(db_err)?;
        Ok(())
    }

    /// A gated read on the primary.
    async fn primary_read(&self) -> Result<Box<dyn ReadTx>, AppError> {
        Ok(Box::new(PrimaryRead::new(self.begin().await?)))
    }
}

#[async_trait]
impl UnitOfWork for PgTenantUnitOfWork {
    async fn begin(&self) -> Result<Box<dyn Tx>, AppError> {
        let tx = self.shard.open(Some(self.begin_statement())).await?;
        Ok(Box::new(tx))
    }

    /// A replica read enters the gate on the replica. A replica that does not hold the tenant
    /// (it has not replayed the tenant's creation yet) is no answer: the read goes to the
    /// primary, whose residency decides. The read is counted in
    /// `rustdrive_replica_reads_total` where it is served.
    async fn begin_read(&self, consistency: ReadConsistency) -> Result<Box<dyn ReadTx>, AppError> {
        let Some(pool) = &self.shard.replica else {
            return self.primary_read().await;
        };
        if consistency == ReadConsistency::Primary {
            let read = self.primary_read().await?;
            replica::count_refused(self.shard.shard(), read.as_ref());
            return Ok(read);
        }
        let mut read = replica::open_read(&self.shard, pool, consistency).await?;
        let read = match self.enter(read.repos()).await {
            Ok(()) => read,
            Err(err) if read.target() == ReadTarget::Replica && is_not_here(&err) => {
                read.finish().await?;
                self.primary_read().await?
            }
            Err(err) => return Err(err),
        };
        replica::count_read(self.shard.shard(), read.target());
        Ok(read)
    }
}

fn is_not_here(err: &AppError) -> bool {
    err.code() == ErrorCode::TenantNotHere
}

/// The [`PgTx`] behind a transaction of this adapter's units of work.
pub(crate) fn pg_tx(tx: &mut dyn Tx) -> Result<&mut PgTx, AppError> {
    tx.as_any_mut()
        .and_then(|any| any.downcast_mut::<PgTx>())
        .ok_or_else(|| AppError::internal("a Postgres transaction is not a PgTx"))
}

/// An open READ COMMITTED transaction.
pub struct PgTx {
    tx: Transaction<'static, Postgres>,
    bus: Option<Arc<dyn EventBus>>,
    /// The highest `seq` appended, published after commit.
    last_event: Option<EventSeq>,
}

impl std::fmt::Debug for PgTx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgTx").finish_non_exhaustive()
    }
}

impl PgTx {
    /// A transaction on a replica: it appends no events, so it wakes no subscriber.
    pub(crate) fn read_only(tx: Transaction<'static, Postgres>) -> Self {
        Self {
            tx,
            bus: None,
            last_event: None,
        }
    }

    /// The connection the repository files run their queries on.
    pub(crate) fn conn(&mut self) -> &mut PgConnection {
        &mut self.tx
    }

    /// Remembers an appended event for the post-commit wake-up.
    pub(crate) fn appended(&mut self, seq: EventSeq) {
        self.last_event = self.last_event.max(Some(seq));
    }
}

#[async_trait]
impl Tx for PgTx {
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn tenants(&mut self) -> &mut dyn TenantRepo {
        self
    }

    fn drives(&mut self) -> &mut dyn DriveRepo {
        self
    }

    fn tree(&mut self) -> &mut dyn TreeRepo {
        self
    }

    fn stars(&mut self) -> &mut dyn StarRepo {
        self
    }

    fn versions(&mut self) -> &mut dyn VersionWriter {
        self
    }

    fn version_history(&mut self) -> &mut dyn VersionHistory {
        self
    }

    fn blobs(&mut self) -> &mut dyn BlobRepo {
        self
    }

    fn uploads(&mut self) -> &mut dyn UploadRepo {
        self
    }

    fn events(&mut self) -> &mut dyn EventWriter {
        self
    }

    fn event_reader(&mut self) -> &mut dyn EventReader {
        self
    }

    fn jobs(&mut self) -> &mut dyn JobQueue {
        self
    }

    fn idempotency(&mut self) -> &mut dyn IdempotencyStore {
        self
    }

    fn rebac_backfill(&mut self) -> &mut dyn RebacBackfillRepo {
        self
    }

    fn outbox(&mut self) -> &mut dyn RelationshipOutbox {
        self
    }

    fn file_requests(&mut self) -> &mut dyn FileRequestRepo {
        self
    }

    fn groups(&mut self) -> &mut dyn GroupRepo {
        self
    }

    fn members(&mut self) -> &mut dyn MemberDirectory {
        self
    }

    fn permissions(&mut self) -> &mut dyn PermissionRepo {
        self
    }

    fn share_index(&mut self) -> &mut dyn ShareIndex {
        self
    }

    fn share_links(&mut self) -> &mut dyn ShareLinkRepo {
        self
    }

    fn metadata(&mut self) -> &mut dyn MetadataRepo {
        self
    }

    fn metadata_schemas(&mut self) -> &mut dyn MetadataSchemaRepo {
        self
    }

    fn labels(&mut self) -> &mut dyn LabelRepo {
        self
    }

    fn annotations(&mut self) -> &mut dyn AnnotationRepo {
        self
    }

    fn comments(&mut self) -> &mut dyn CommentRepo {
        self
    }

    fn credentials(&mut self) -> &mut dyn rustdrive_application::ports::CredentialStore {
        self
    }

    fn bucket_aliases(&mut self) -> &mut dyn BucketAliasRepo {
        self
    }

    fn object_keys(&mut self) -> &mut dyn ObjectKeyIndex {
        self
    }

    fn s3_multipart(&mut self) -> &mut dyn rustdrive_application::ports::MultipartRepo {
        self
    }

    fn dav_locks(&mut self) -> &mut dyn DavLockRepo {
        self
    }

    fn egress_settings(&mut self) -> &mut dyn rustdrive_application::ports::EgressSettingsRepo {
        self
    }

    // Phase 6 (decision C22).
    fn confirmation_tokens(
        &mut self,
    ) -> &mut dyn rustdrive_application::ports::ConfirmationTokenRepo {
        self
    }

    // Phase 6: published sites (W2-SITES-CORE).
    fn sites(&mut self) -> &mut dyn rustdrive_application::ports::SiteRepo {
        self
    }

    fn site_snapshots(&mut self) -> &mut dyn rustdrive_application::ports::SiteSnapshotRepo {
        self
    }

    // Quotas and usage metering (Q9).
    fn usage(&mut self) -> &mut dyn rustdrive_application::ports::UsageRepo {
        self
    }

    fn quotas(&mut self) -> &mut dyn rustdrive_application::ports::QuotaRepo {
        self
    }

    fn usage_reports(&mut self) -> &mut dyn rustdrive_application::ports::UsageReports {
        self
    }

    fn usage_snapshots(&mut self) -> &mut dyn rustdrive_application::ports::UsageSnapshotRepo {
        self
    }

    // Retention and legal hold.
    fn retention(&mut self) -> &mut dyn rustdrive_application::ports::RetentionRepo {
        self
    }

    fn retention_due(&mut self) -> &mut dyn rustdrive_application::ports::RetentionDue {
        self
    }

    fn legal_holds(&mut self) -> &mut dyn rustdrive_application::ports::LegalHoldRepo {
        self
    }

    // Thumbnails.
    fn thumbnails(&mut self) -> &mut dyn rustdrive_application::ports::ThumbnailRepo {
        self
    }

    // AI insights.
    fn insights(&mut self) -> &mut dyn rustdrive_application::ports::InsightRepo {
        self
    }

    fn ai_consent(&mut self) -> &mut dyn rustdrive_application::ports::AiConsentRepo {
        self
    }

    fn ai_usage(&mut self) -> &mut dyn rustdrive_application::ports::AiUsageRepo {
        self
    }

    fn ipfs_pins(&mut self) -> &mut dyn rustdrive_application::ports::IpfsPinRepo {
        self
    }

    fn remote_pinning_settings(
        &mut self,
    ) -> &mut dyn rustdrive_application::ports::RemotePinningSettingsRepo {
        self
    }

    // Phase 6, W2-ARCHIVE.
    fn arweave_archives(&mut self) -> &mut dyn rustdrive_application::ports::ArweaveArchiveRepo {
        self
    }

    fn credits(&mut self) -> &mut dyn rustdrive_application::ports::CreditsRepo {
        self
    }

    fn anchoring_settings(
        &mut self,
    ) -> &mut dyn rustdrive_application::ports::AnchoringSettingsRepo {
        self
    }

    fn audit_anchors(&mut self) -> &mut dyn rustdrive_application::ports::AuditAnchorRepo {
        self
    }

    fn webhooks(&mut self) -> &mut dyn rustdrive_application::ports::WebhookRepo {
        self
    }

    fn webhook_deliveries(&mut self) -> &mut dyn rustdrive_application::ports::WebhookDeliveryRepo {
        self
    }

    // Phase 5: hook administration (W2-HOOK-ADMIN).
    fn hook_components(&mut self) -> &mut dyn rustdrive_application::ports::HookComponentRepo {
        self
    }

    fn hook_bindings(&mut self) -> &mut dyn rustdrive_application::ports::HookBindingRepo {
        self
    }

    fn hook_runs(&mut self) -> &mut dyn rustdrive_application::ports::HookRunRepo {
        self
    }

    async fn gate_tenant(
        &mut self,
        tenant: TenantId,
        allow_fenced: bool,
    ) -> Result<bool, AppError> {
        crate::residency::passes(&mut self.tx, tenant, allow_fenced).await
    }

    async fn commit(self: Box<Self>) -> Result<(), AppError> {
        // A span per commit, so a trace shows the transaction a request or job committed.
        let span = tracing::info_span!("db.commit", otel.kind = "client");
        self.tx.commit().instrument(span).await.map_err(db_err)?;
        // The API's consistency layer stamps a token on the response of a request that wrote.
        rustdrive_application::consistency::note_commit();
        if let (Some(bus), Some(seq)) = (self.bus, self.last_event)
            && let Err(err) = bus.publish(seq).await
        {
            tracing::warn!(error = %err, seq = seq.0, "event wake-up not published");
        }
        Ok(())
    }

    async fn rollback(self: Box<Self>) -> Result<(), AppError> {
        self.tx.rollback().await.map_err(db_err)
    }
}
