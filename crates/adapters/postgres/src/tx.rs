//! [`UnitOfWork`] over one Postgres transaction.
//!
//! [`PgTx`] implements every transactional repository port, one `impl` block per file
//! (`nodes.rs` holds `impl TreeRepo for PgTx`, and so on), so each accessor returns the
//! transaction itself. Dropping a `PgTx` without committing rolls it back (sqlx issues the
//! ROLLBACK when the connection returns to the pool).
//!
//! With an [`EventBus`], a transaction that appended events publishes the highest `seq` it
//! wrote once it has committed (decision B4); a failed publish only loses the wake-up.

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
use rustdrive_application::{AppError, PrimaryRead, ReadConsistency, ReadTx, Tx, UnitOfWork};
use rustdrive_domain::shard::PlacementEpoch;
use rustdrive_domain::{EventSeq, TenantId};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use tracing::Instrument;

use crate::Database;
use crate::error::db_err;
use crate::replica::{self, ReplicaPool};

/// Begins transactions on the shared pool, and read transactions on the database's replica
/// pool when it has one (phase 7, decision S7).
#[derive(Debug, Clone)]
pub struct PgUnitOfWork {
    pool: PgPool,
    replica: Option<ReplicaPool>,
    bus: Option<Arc<dyn EventBus>>,
}

impl PgUnitOfWork {
    pub fn new(db: &Database) -> Self {
        Self {
            pool: db.pool().clone(),
            replica: db.replica().cloned(),
            bus: None,
        }
    }

    /// Publishes committed events on `bus`.
    #[must_use]
    pub fn with_bus(mut self, bus: Arc<dyn EventBus>) -> Self {
        self.bus = Some(bus);
        self
    }

    /// This shard's transactions for `tenant` at placement `epoch` (phase 8, decision T5): the
    /// router's binding of a tenant to its shard. Until the tenant gate is wired (W2-GATE's
    /// `PgTenantUnitOfWork`, which calls `rustdrive_enter_tenant` after `BEGIN`), the
    /// transactions are the shard's own.
    pub fn for_tenant(&self, tenant: TenantId, epoch: PlacementEpoch) -> Arc<dyn UnitOfWork> {
        let _ = (tenant, epoch);
        Arc::new(self.clone())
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
        let tx = self.pool.begin().await.map_err(db_err)?;
        Ok(Box::new(PgTx {
            tx,
            bus: self.bus.clone(),
            last_event: None,
        }))
    }

    async fn begin_read(&self, consistency: ReadConsistency) -> Result<Box<dyn ReadTx>, AppError> {
        match &self.replica {
            Some(pool) => replica::begin_read(self, pool, consistency).await,
            None => Ok(Box::new(PrimaryRead::new(self.begin().await?))),
        }
    }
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
