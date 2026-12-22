//! In-memory fakes of every port, for tests (feature `fakes`, always on in this crate's tests).
//!
//! The transactional repositories share one [`FakeState`] behind an async mutex.
//! [`FakeUnitOfWork::begin`] takes the lock for the whole transaction and snapshots the state,
//! so transactions are serializable; a commit keeps the changes, a drop restores the snapshot.
//! Each repository trait is implemented for [`FakeTx`] in the file named after its port, with
//! its table type next to it. A stream extends only its own port's file.
//!
//! [`FakeWorld`] wires every fake into [`Services`] with one tenant and helpers to seed drives
//! and build request contexts.

mod annotation_repo;
mod audit_log;
mod auth;
mod authz;
mod blob_repo;
mod blob_store;
mod clock;
mod comment_repo;
mod drive_repo;
mod event_bus;
mod event_reader;
mod event_writer;
mod file_request_repo;
mod group_repo;
mod hook_runner;
mod id_gen;
mod idempotency_store;
mod job_queue;
mod kms;
mod label_repo;
mod member_directory;
mod metadata_repo;
mod metadata_schema_repo;
pub mod move_verifier;
mod permission_repo;
mod rate_limiter;
mod rebac;
mod rebac_backfill;
mod rebac_mirror;
mod relationship_outbox;
mod schema_validator;
mod search_index;
mod share_index;
mod share_link_repo;
mod singleton_lock;
mod star_repo;
pub mod tenant_directory;
pub mod tenant_mover;
pub mod tenant_replicator;
// tui-console: the operator API (K13).
pub mod operator;
mod tenant_repo;
mod tree_repo;
mod upload_repo;
mod version_history;
mod version_writer;
mod virus_scan;
// Phase 4a.
mod bucket_alias_repo;
mod credential_authenticator;
mod credential_store;
mod dav_lock_repo;
mod multipart_repo;
mod object_key_index;
mod role_directory;
// Phase 5.
mod egress_client;
mod egress_settings_repo;
mod hook_binding_repo;
mod hook_component_repo;
mod hook_run_repo;
#[cfg(test)]
mod phase5_tests;
mod webhook_delivery_repo;
mod webhook_repo;
// Phase 6.
mod anchoring_settings_repo;
mod arweave;
mod arweave_archive_repo;
mod audit_anchor_repo;
mod confirmation_token_repo;
mod credits_repo;
mod hooked_ipfs;
mod ipfs;
mod ipfs_pin_repo;
#[cfg(test)]
mod phase6_tests;
mod remote_pinning;
mod remote_pinning_settings_repo;
mod site_repo;
mod site_snapshot_repo;
// Quotas and usage metering.
mod usage_repo;
mod usage_reports;
// Retention and legal hold.
mod retention_due;
mod retention_repo;
// Thumbnails.
pub mod thumbnail_renderer;
mod thumbnail_repo;
// The AI metadata pipeline.
mod ai_repos;
mod insight_repo;
pub mod model_gateway;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use rustdrive_domain::{
    Cipher, Drive, DriveId, DriveKind, DriveMember, DriveRole, DriveSlug, Event, EventKind,
    NewNode, Node, NodeId, NodeKind, NodeName, OrgId, Permission, Role, Scope, SubjectId, Tenant,
    TenantId, Timestamp,
};
use tokio::sync::{Mutex, OwnedMutexGuard};
use uuid::Uuid;

pub use annotation_repo::AnnotationTable;
pub use audit_log::FakeAuditLog;
pub use auth::{FakeAuthPort, FakeAuthenticator, FakeTenantResolver};
pub use authz::FakeAuthz;
pub use blob_repo::BlobTable;
pub use blob_store::{BlobCalls, FakeBlobStore};
pub use clock::FakeClock;
pub use comment_repo::CommentTable;
pub use drive_repo::DriveTable;
pub use event_bus::FakeEventBus;
pub use event_writer::EventTable;
pub use file_request_repo::FileRequestTable;
pub use group_repo::GroupTable;
pub use hook_runner::{FakeHooks, RecordedRun};
pub use hooked_ipfs::{Before, HookedIpfs};
pub use id_gen::FakeIds;
pub use idempotency_store::IdempotencyTable;
pub use job_queue::JobTable;
pub use kms::FakeKms;
pub use label_repo::LabelTable;
pub use member_directory::MemberTable;
pub use metadata_repo::MetadataTable;
pub use metadata_schema_repo::SchemaTable;
pub use operator::{FakeOperatorCatalog, FakeShardReports, ShardMode};
pub use permission_repo::PermissionTable;
pub use rate_limiter::FakeRateLimiter;
pub use rebac::FakeRebac;
pub use rebac_backfill::BackfillTable;
pub use rebac_mirror::MirroredRebac;
pub use relationship_outbox::OutboxTable;
pub use schema_validator::FakeSchemaValidator;
pub use search_index::FakeSearchIndex;
pub use share_index::ShareIndexTable;
pub use share_link_repo::ShareLinkTable;
pub use singleton_lock::FakeSingletonLock;
pub use star_repo::StarTable;
pub use tenant_repo::TenantTable;
pub use tree_repo::NodeTable;
pub use upload_repo::UploadTable;
pub use version_writer::VersionTable;
pub use virus_scan::{EICAR, FakeVirusScan};
// Phase 4a.
pub use bucket_alias_repo::BucketAliasTable;
pub use credential_authenticator::FakeCredentialAuthenticator;
pub use credential_store::CredentialTable;
pub use dav_lock_repo::DavLockTable;
pub use multipart_repo::MultipartTable;
pub use role_directory::FakeRoleDirectory;
// Phase 5.
pub use egress_client::{FakeEgress, StreamedRequest, response};
pub use egress_settings_repo::EgressSettingsTable;
pub use hook_binding_repo::HookBindingTable;
pub use hook_component_repo::HookComponentTable;
pub use hook_run_repo::HookRunTable;
pub use webhook_delivery_repo::WebhookDeliveryTable;
pub use webhook_repo::WebhookTable;
// Phase 6.
pub use ai_repos::{AiConsentTable, AiUsageTable};
pub use anchoring_settings_repo::AnchoringSettingsTable;
pub use arweave::{FAKE_WALLET, FakeArweave, StoredItem};
pub use arweave_archive_repo::ArweaveArchiveTable;
pub use audit_anchor_repo::AuditAnchorTable;
pub use confirmation_token_repo::ConfirmationTokenTable;
pub use credits_repo::CreditTable;
pub use insight_repo::InsightTable;
pub use ipfs::FakeIpfs;
pub use ipfs_pin_repo::IpfsPinTable;
pub use remote_pinning::{FakeRemotePinning, RemoteCall};
pub use remote_pinning_settings_repo::RemotePinningTable;
pub use retention_repo::{RetentionTable, StoredRevision};
pub use site_repo::SiteTable;
pub use site_snapshot_repo::SiteSnapshotTable;
pub use thumbnail_renderer::FakeThumbnailRenderer;
pub use thumbnail_repo::ThumbnailTable;
pub use usage_repo::{QuotaRow, UsageTable, UserRow};
pub use usage_reports::UsageReportTable;
// The AI metadata pipeline.
pub use model_gateway::{FAKE_USAGE, FakeModelGateway, GatewayRequest};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::outbox::{DeliveryTiming, Relationships};
use crate::ports::page::{Page, PageCursor, PageRequest};
use crate::ports::{
    AnnotationRepo, BlobRepo, Clock, CommentRepo, DriveRepo, EventReader, EventWriter,
    FileRequestRepo, GroupRepo, IdempotencyStore, JobQueue, LabelRepo, MemberDirectory,
    MetadataRepo, MetadataSchemaRepo, PermissionRepo, RebacBackfillRepo, RelationshipOutbox,
    ShareIndex, ShareLinkRepo, StarRepo, TenantRepo, TreeRepo, UploadRepo, VersionHistory,
    VersionWriter,
};
use crate::uow::{Tx, UnitOfWork};
use crate::usecases::{Services, Settings};

/// Every table of the fake database.
#[derive(Debug, Clone, Default)]
pub struct FakeState {
    pub tenants: TenantTable,
    pub drives: DriveTable,
    pub tree: NodeTable,
    pub stars: StarTable,
    pub versions: VersionTable,
    pub blobs: BlobTable,
    pub uploads: UploadTable,
    pub events: EventTable,
    pub jobs: JobTable,
    pub idempotency: IdempotencyTable,
    pub outbox: OutboxTable,
    pub backfill: BackfillTable,
    pub permissions: PermissionTable,
    pub share_index: ShareIndexTable,
    pub share_links: ShareLinkTable,
    pub file_requests: FileRequestTable,
    pub groups: GroupTable,
    pub members: MemberTable,
    pub metadata: MetadataTable,
    pub metadata_schemas: SchemaTable,
    pub labels: LabelTable,
    pub annotations: AnnotationTable,
    pub comments: CommentTable,
    // Phase 4a.
    pub credentials: CredentialTable,
    pub bucket_aliases: BucketAliasTable,
    pub dav_locks: DavLockTable,
    pub s3_multipart: MultipartTable,
    // Phase 5.
    pub webhooks: WebhookTable,
    pub webhook_deliveries: WebhookDeliveryTable,
    pub hook_components: HookComponentTable,
    pub hook_bindings: HookBindingTable,
    pub hook_runs: HookRunTable,
    pub egress_settings: EgressSettingsTable,
    // Phase 6.
    pub ipfs_pins: IpfsPinTable,
    pub remote_pinning: RemotePinningTable,
    pub arweave_archives: ArweaveArchiveTable,
    pub credits: CreditTable,
    pub confirmation_tokens: ConfirmationTokenTable,
    pub anchoring_settings: AnchoringSettingsTable,
    pub audit_anchors: AuditAnchorTable,
    pub sites: SiteTable,
    pub site_snapshots: SiteSnapshotTable,
    // Quotas and usage metering.
    pub usage: UsageTable,
    pub usage_reports: UsageReportTable,
    // Retention and legal hold.
    pub retention: RetentionTable,
    // Thumbnails.
    pub thumbnails: ThumbnailTable,
    // AI insights.
    pub insights: InsightTable,
    pub ai_consent: AiConsentTable,
    pub ai_usage: AiUsageTable,
    // Phase 8.
    /// Tenants the fake shard does not hold as `active` (every other tenant is `active`).
    pub residency: BTreeMap<TenantId, FakeResidency>,
}

/// A residency other than `active`, for [`Tx::gate_tenant`] (phase 8, T5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FakeResidency {
    /// Being moved away: only drain tasks may write.
    Fenced,
    /// `importing` or `departed`: nothing may write.
    NotHere,
}

/// The fake database.
#[derive(Debug)]
pub struct FakeUnitOfWork {
    state: Arc<Mutex<FakeState>>,
    clock: Arc<FakeClock>,
    /// Shared with open transactions: commits left until the one that fails, of whichever
    /// transaction (0: none fails).
    fail_next_commit: Arc<AtomicUsize>,
}

impl FakeUnitOfWork {
    pub fn new(clock: Arc<FakeClock>) -> Self {
        Self::with_state(FakeState::default(), clock)
    }

    pub fn with_state(state: FakeState, clock: Arc<FakeClock>) -> Self {
        Self {
            state: Arc::new(Mutex::new(state)),
            clock,
            fail_next_commit: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// A copy of the committed state, for assertions.
    pub async fn state(&self) -> FakeState {
        self.state.lock().await.clone()
    }

    /// Sets `tenant`'s residency on the fake shard (`None`: `active`).
    pub async fn set_residency(&self, tenant: TenantId, residency: Option<FakeResidency>) {
        let mut state = self.state.lock().await;
        match residency {
            Some(r) => state.residency.insert(tenant, r),
            None => state.residency.remove(&tenant),
        };
    }

    /// The shared state, for fakes that answer from it (e.g. [`FakeAuthz`]).
    pub fn shared_state(&self) -> Arc<Mutex<FakeState>> {
        self.state.clone()
    }

    /// Committed events of `kind`, in order.
    pub async fn events_of(&self, kind: EventKind) -> Vec<Event> {
        let state = self.state.lock().await;
        state
            .events
            .events
            .iter()
            .filter(|e| e.kind == kind)
            .cloned()
            .collect()
    }

    /// Makes the next commit fail with `unavailable`, as a lost database connection would.
    ///
    /// The flag is consumed by a commit only, not by `begin` or `rollback`: `RebacAuthz` reads
    /// nodes in transactions it rolls back, and those must not use up the failure meant for the
    /// use case's commit. A use case that fails before committing leaves the flag set for the
    /// next commit in the test.
    pub fn fail_next_commit(&self) {
        self.fail_commit_number(1);
    }

    /// Makes the `n`-th commit from now fail (1: the next one), like
    /// [`Self::fail_next_commit`]: a use case committing in several transactions stops after
    /// `n - 1` of them, as a crash between two would leave it. `0` cancels.
    pub fn fail_commit_number(&self, n: usize) {
        self.fail_next_commit.store(n, Ordering::SeqCst);
    }
}

#[async_trait]
impl UnitOfWork for FakeUnitOfWork {
    async fn begin(&self) -> Result<Box<dyn Tx>, AppError> {
        let guard = self.state.clone().lock_owned().await;
        let snapshot = Some(guard.clone());
        Ok(Box::new(FakeTx {
            guard,
            snapshot,
            now: self.clock.now(),
            fail_commit: self.fail_next_commit.clone(),
        }))
    }
}

/// An open fake transaction. Every repository trait is implemented on it.
#[derive(Debug)]
pub struct FakeTx {
    guard: OwnedMutexGuard<FakeState>,
    /// State before the transaction; restored unless committed.
    snapshot: Option<FakeState>,
    /// The transaction's time (what `now()` would be in the database).
    now: Timestamp,
    fail_commit: Arc<AtomicUsize>,
}

impl FakeTx {
    pub(crate) fn state(&mut self) -> &mut FakeState {
        &mut self.guard
    }

    pub(crate) fn now(&self) -> Timestamp {
        self.now
    }
}

impl Drop for FakeTx {
    fn drop(&mut self) {
        if let Some(before) = self.snapshot.take() {
            *self.guard = before;
        }
    }
}

#[async_trait]
impl Tx for FakeTx {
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
    fn groups(&mut self) -> &mut dyn GroupRepo {
        self
    }
    fn members(&mut self) -> &mut dyn MemberDirectory {
        self
    }
    fn outbox(&mut self) -> &mut dyn RelationshipOutbox {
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
    fn file_requests(&mut self) -> &mut dyn FileRequestRepo {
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
    fn credentials(&mut self) -> &mut dyn crate::ports::CredentialStore {
        self
    }
    fn bucket_aliases(&mut self) -> &mut dyn crate::ports::BucketAliasRepo {
        self
    }
    fn dav_locks(&mut self) -> &mut dyn crate::ports::DavLockRepo {
        self
    }
    fn s3_multipart(&mut self) -> &mut dyn crate::ports::MultipartRepo {
        self
    }
    fn object_keys(&mut self) -> &mut dyn crate::ports::ObjectKeyIndex {
        self
    }
    fn webhooks(&mut self) -> &mut dyn crate::ports::WebhookRepo {
        self
    }
    fn webhook_deliveries(&mut self) -> &mut dyn crate::ports::WebhookDeliveryRepo {
        self
    }
    fn hook_components(&mut self) -> &mut dyn crate::ports::HookComponentRepo {
        self
    }
    fn hook_bindings(&mut self) -> &mut dyn crate::ports::HookBindingRepo {
        self
    }
    fn hook_runs(&mut self) -> &mut dyn crate::ports::HookRunRepo {
        self
    }
    fn egress_settings(&mut self) -> &mut dyn crate::ports::EgressSettingsRepo {
        self
    }
    fn confirmation_tokens(&mut self) -> &mut dyn crate::ports::ConfirmationTokenRepo {
        self
    }
    fn ipfs_pins(&mut self) -> &mut dyn crate::ports::IpfsPinRepo {
        self
    }
    fn remote_pinning_settings(&mut self) -> &mut dyn crate::ports::RemotePinningSettingsRepo {
        self
    }
    fn arweave_archives(&mut self) -> &mut dyn crate::ports::ArweaveArchiveRepo {
        self
    }
    fn credits(&mut self) -> &mut dyn crate::ports::CreditsRepo {
        self
    }
    fn anchoring_settings(&mut self) -> &mut dyn crate::ports::AnchoringSettingsRepo {
        self
    }
    fn audit_anchors(&mut self) -> &mut dyn crate::ports::AuditAnchorRepo {
        self
    }
    fn sites(&mut self) -> &mut dyn crate::ports::SiteRepo {
        self
    }
    fn site_snapshots(&mut self) -> &mut dyn crate::ports::SiteSnapshotRepo {
        self
    }
    fn usage(&mut self) -> &mut dyn crate::ports::UsageRepo {
        self
    }
    fn quotas(&mut self) -> &mut dyn crate::ports::QuotaRepo {
        self
    }
    fn usage_reports(&mut self) -> &mut dyn crate::ports::UsageReports {
        self
    }

    fn usage_snapshots(&mut self) -> &mut dyn crate::ports::UsageSnapshotRepo {
        self
    }

    fn retention(&mut self) -> &mut dyn crate::ports::RetentionRepo {
        self
    }

    fn retention_due(&mut self) -> &mut dyn crate::ports::RetentionDue {
        self
    }

    fn legal_holds(&mut self) -> &mut dyn crate::ports::LegalHoldRepo {
        self
    }

    fn thumbnails(&mut self) -> &mut dyn crate::ports::ThumbnailRepo {
        self
    }

    fn insights(&mut self) -> &mut dyn crate::ports::InsightRepo {
        self
    }

    fn ai_consent(&mut self) -> &mut dyn crate::ports::AiConsentRepo {
        self
    }

    fn ai_usage(&mut self) -> &mut dyn crate::ports::AiUsageRepo {
        self
    }

    async fn gate_tenant(
        &mut self,
        tenant: TenantId,
        allow_fenced: bool,
    ) -> Result<bool, AppError> {
        Ok(match self.guard.residency.get(&tenant) {
            None => true,
            Some(FakeResidency::Fenced) => allow_fenced,
            Some(FakeResidency::NotHere) => false,
        })
    }

    async fn commit(mut self: Box<Self>) -> Result<(), AppError> {
        // Commits are serialized: the transaction holds the state's lock.
        let left = self.fail_commit.load(Ordering::SeqCst);
        if left > 0 {
            self.fail_commit.store(left - 1, Ordering::SeqCst);
        }
        if left == 1 {
            return Err(AppError::unavailable("injected commit failure"));
        }
        self.snapshot = None;
        Ok(())
    }

    async fn rollback(self: Box<Self>) -> Result<(), AppError> {
        Ok(())
    }
}

/// Offset-based paging for fakes: the cursor is the number of items already returned.
pub(crate) fn paginate<T>(items: Vec<T>, page: &PageRequest) -> Page<T> {
    let skip = page
        .after
        .as_ref()
        .and_then(|c| c.0.parse::<usize>().ok())
        .unwrap_or(0);
    let total = items.len();
    let items: Vec<T> = items
        .into_iter()
        .skip(skip)
        .take(page.limit_usize())
        .collect();
    let end = skip + items.len();
    let next = (end < total).then(|| PageCursor(end.to_string()));
    Page { items, next }
}

/// The `AuthzPort` a [`FakeWorld`] gives its use cases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestAuthz {
    /// [`FakeAuthz`]: the phase-1 drive-membership rule.
    Phase1,
    /// [`crate::authz::RebacAuthz`] over [`MirroredRebac`], whose graph holds the
    /// relationships the outbox would have written for the fake database.
    Rebac,
}

impl TestAuthz {
    /// The environment variable that picks the backend of [`FakeWorld::new`].
    pub const ENV: &'static str = "RUSTDRIVE_TEST_AUTHZ";

    /// `RUSTDRIVE_TEST_AUTHZ=rebac` runs every suite over `RebacAuthz`; unset or `phase1`
    /// keeps the phase-1 rule. Any other value panics, so a typo never passes silently.
    pub fn from_env() -> Self {
        match std::env::var(Self::ENV).as_deref() {
            Err(_) | Ok("" | "phase1") => TestAuthz::Phase1,
            Ok("rebac") => TestAuthz::Rebac,
            Ok(other) => panic!("{} must be phase1 or rebac, not {other:?}", Self::ENV),
        }
    }
}

/// Every fake wired into [`Services`], with one seeded tenant.
#[derive(Debug, Clone)]
pub struct FakeWorld {
    pub services: Services,
    pub uow: Arc<FakeUnitOfWork>,
    /// The phase-1 rule; with [`TestAuthz::Rebac`] it only names the candidate drives.
    pub authz: Arc<FakeAuthz>,
    /// The `ReBAC` graph behind [`TestAuthz::Rebac`] (unused by the phase-1 rule): it mirrors
    /// the fake database, so it proves decisions, not relationship writes.
    pub graph: Arc<MirroredRebac>,
    pub blobs: Arc<FakeBlobStore>,
    pub kms: Arc<FakeKms>,
    pub audit: Arc<FakeAuditLog>,
    pub hooks: Arc<FakeHooks>,
    pub clock: Arc<FakeClock>,
    pub ids: Arc<FakeIds>,
    /// The graph the use cases' relationship writes are delivered to.
    pub rebac: Arc<FakeRebac>,
    /// Phase 6: the publishing ports behind [`FakeWorld::publishing`].
    pub ipfs: Arc<FakeIpfs>,
    pub remote_pinning: Arc<FakeRemotePinning>,
    pub arweave: Arc<FakeArweave>,
    tenant: TenantId,
}

impl Default for FakeWorld {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeWorld {
    /// A world whose authorization backend [`TestAuthz::from_env`] picks.
    pub fn new() -> Self {
        Self::with_authz(TestAuthz::from_env())
    }

    pub fn with_authz(backend: TestAuthz) -> Self {
        let clock = Arc::new(FakeClock::default());
        let tenant = test_tenant(TenantId::from_uuid(Uuid::from_u128(0xA)), clock.now());
        let mut state = FakeState::default();
        state.tenants.tenants.insert(tenant.id, tenant.clone());
        let uow = Arc::new(FakeUnitOfWork::with_state(state, clock.clone()));
        let authz = Arc::new(FakeAuthz::new(uow.shared_state()));
        let blobs = Arc::new(FakeBlobStore::default());
        let kms = Arc::new(FakeKms);
        let audit = Arc::new(FakeAuditLog::default());
        let hooks = Arc::new(FakeHooks::default());
        let ids = Arc::new(FakeIds::default());
        let rebac = Arc::new(FakeRebac::default());
        let relationships =
            Relationships::new(rebac.clone(), uow.clone(), DeliveryTiming::default());
        let graph = Arc::new(MirroredRebac::new(uow.shared_state(), authz.clone()));
        let authz_port: Arc<dyn crate::ports::AuthzPort> = match backend {
            TestAuthz::Phase1 => authz.clone(),
            TestAuthz::Rebac => Arc::new(crate::authz::RebacAuthz::new(
                graph.clone(),
                uow.clone(),
                authz.clone(),
            )),
        };
        let services = Services {
            uow: uow.clone(),
            authz: authz_port,
            blobs: blobs.clone(),
            kms: kms.clone(),
            keys: crate::content::ContentKeys::new(kms.clone()),
            audit: audit.clone(),
            hooks: hooks.clone(),
            clock: clock.clone(),
            ids: ids.clone(),
            relationships,
            rate_limiter: Arc::new(FakeRateLimiter::new(clock.clone())),
            search: Arc::new(FakeSearchIndex::new(uow.shared_state())),
            schemas: Arc::new(FakeSchemaValidator),
            routes: crate::tenancy::RoutingKeys::local(),
            settings: Settings::default(),
        };
        Self {
            services,
            uow,
            authz,
            graph,
            blobs,
            kms,
            audit,
            hooks,
            clock,
            ids,
            rebac,
            ipfs: Arc::default(),
            remote_pinning: Arc::default(),
            arweave: Arc::default(),
            tenant: tenant.id,
        }
    }

    /// Every publishing port on, backed by this world's fakes (phase 6).
    pub fn publishing(&self) -> crate::publishing::Publishing {
        crate::publishing::Publishing {
            ipfs: Some(self.ipfs.clone()),
            remote_pinning: Some(self.remote_pinning.clone()),
            arweave: Some(self.arweave.clone()),
            confirmations: crate::confirmations::Confirmations::default(),
            arweave_settings: crate::publishing::ArweaveSettings::default(),
        }
    }

    /// The seeded tenant.
    pub fn tenant(&self) -> TenantId {
        self.tenant
    }

    /// A tenant ID that owns nothing here.
    pub fn other_tenant(&self) -> TenantId {
        TenantId::from_uuid(Uuid::from_u128(0xB))
    }

    /// A member of the seeded tenant with read and write scopes.
    pub fn ctx(&self, subject: &str) -> RequestContext {
        let roles = BTreeSet::from([Role::Member]);
        RequestContext {
            install_permissions: std::collections::BTreeSet::new(),
            tenant: self.tenant,
            subject: SubjectId::new(subject),
            permissions: crate::auth::roles::permissions_for(&roles),
            roles,
            scopes: BTreeSet::from([Scope::Read, Scope::Write]),
            request_id: None,
        }
    }

    /// Like [`Self::ctx`] with the admin role, every permission and every scope.
    pub fn admin_ctx(&self, subject: &str) -> RequestContext {
        RequestContext {
            roles: BTreeSet::from([Role::Admin]),
            permissions: Permission::ALL.into_iter().collect(),
            scopes: Scope::ALL.into_iter().collect(),
            ..self.ctx(subject)
        }
    }

    /// An S3 or WebDAV caller: `subject` as a member, through a credential with `scope`
    /// (phase 4a). The key ID is derived from the subject, so each subject has one.
    pub fn principal(
        &self,
        subject: &str,
        scope: crate::credentials::CredentialScope,
    ) -> crate::credentials::Principal {
        let ctx = RequestContext {
            scopes: scope.token_scopes(),
            ..self.ctx(subject)
        };
        let seed = subject.bytes().fold(0u8, u8::wrapping_add);
        crate::credentials::Principal {
            ctx,
            scope,
            key_id: rustdrive_domain::KeyId::generate(
                &[seed; rustdrive_domain::KeyId::RANDOM_BYTES],
            ),
        }
    }

    /// Records `subject` as a user of the seeded tenant, as their first request would
    /// (grants and group memberships name only such users).
    pub async fn join(&self, subject: &str) {
        let mut state = self.uow.state.lock().await;
        let key = (self.tenant, SubjectId::new(subject));
        state.members.users.insert(key, self.clock.now());
    }

    /// Seeds version 1 of hook component `name` (empty bytes) and an enabled binding of it
    /// to `trigger` with no filter, priority 0 and failing closed (phase 5). The runs go to
    /// [`FakeHooks`].
    pub async fn bind_hook(
        &self,
        name: &str,
        trigger: rustdrive_domain::HookTrigger,
    ) -> rustdrive_domain::HookBinding {
        use rustdrive_domain::{HookBinding, HookBindingId, HookComponent, HookComponentId};
        let at = self.clock.now();
        let component = HookComponent {
            id: HookComponentId::from_uuid(crate::ports::IdGen::next(&*self.ids)),
            tenant: self.tenant,
            name: rustdrive_domain::HookName::parse(name).expect("a valid hook name"),
            version: 1,
            sha256: "0".repeat(64),
            wit_version: rustdrive_domain::hook::WIT_VERSION.to_owned(),
            size: 0,
            created_by: SubjectId::new("admin"),
            created_at: at,
        };
        let binding = HookBinding {
            id: HookBindingId::from_uuid(crate::ports::IdGen::next(&*self.ids)),
            tenant: self.tenant,
            component: component.id,
            trigger,
            filter: rustdrive_domain::HookFilter::default(),
            priority: 0,
            enabled: true,
            fail_open: false,
            created_at: at,
            updated_at: at,
        };
        let mut state = self.uow.state.lock().await;
        let row = (component.clone(), bytes::Bytes::new());
        state
            .hook_components
            .components
            .insert((self.tenant, component.id), row);
        state
            .hook_bindings
            .bindings
            .insert((self.tenant, binding.id), binding.clone());
        binding
    }

    /// Stores `binding` as changed (filter, priority, `fail_open`).
    pub async fn store_binding(&self, binding: rustdrive_domain::HookBinding) {
        let mut state = self.uow.state.lock().await;
        state
            .hook_bindings
            .bindings
            .insert((binding.tenant, binding.id), binding);
    }

    /// Seeds `owner`'s personal drive and its root folder.
    pub async fn personal_drive(&self, owner: &str) -> (Drive, Node) {
        let kind = DriveKind::Personal {
            owner: SubjectId::new(owner),
        };
        self.seed_drive(kind, "My Drive", owner).await
    }

    /// Seeds a shared drive with `organizer` as its organizer.
    pub async fn shared_drive(&self, name: &str, organizer: &str) -> (Drive, Node) {
        let seeded = self.seed_drive(DriveKind::Shared, name, organizer).await;
        self.add_member(seeded.0.id, organizer, DriveRole::Organizer)
            .await;
        seeded
    }

    /// Adds `subject` to a shared drive with `role`.
    pub async fn add_member(&self, drive: DriveId, subject: &str, role: DriveRole) {
        let member = DriveMember {
            tenant: self.tenant,
            drive,
            subject: SubjectId::new(subject),
            role,
            added_by: SubjectId::new(subject),
            added_at: self.clock.now(),
        };
        let mut state = self.uow.state.lock().await;
        state
            .drives
            .members
            .insert((drive, member.subject.clone()), member);
    }

    async fn seed_drive(&self, kind: DriveKind, name: &str, by: &str) -> (Drive, Node) {
        let at = self.clock.now();
        let drive_id = DriveId::from_uuid(crate::ports::IdGen::next(&*self.ids));
        let root = Node::root(
            self.tenant,
            drive_id,
            NewNode {
                id: NodeId::from_uuid(crate::ports::IdGen::next(&*self.ids)),
                kind: NodeKind::Folder,
                name: NodeName::parse(name).unwrap_or_else(|_| unreachable_name()),
                created_by: SubjectId::new(by),
                at,
            },
        );
        let mut state = self.uow.state.lock().await;
        let slug = match kind {
            DriveKind::Personal { .. } => DriveSlug::personal(drive_id),
            DriveKind::Shared => {
                let taken: Vec<DriveSlug> = state
                    .drives
                    .drives
                    .values()
                    .map(|d| d.slug.clone())
                    .collect();
                DriveSlug::from_name(name).first_free(&taken)
            }
        };
        let drive = Drive {
            id: drive_id,
            tenant: self.tenant,
            kind,
            name: name.to_owned(),
            slug,
            root: root.id,
            created_by: SubjectId::new(by),
            created_at: at,
        };
        state.drives.drives.insert(drive.id, drive.clone());
        state.tree.nodes.insert(root.id, root.clone());
        (drive, root)
    }
}

fn unreachable_name() -> NodeName {
    NodeName::parse("drive").unwrap_or_else(|e| panic!("static name is valid: {e}"))
}

/// A tenant with fixed, fake secrets.
pub fn test_tenant(id: TenantId, at: Timestamp) -> Tenant {
    Tenant {
        id,
        org: OrgId::new(format!("org-{id}")),
        name: "Test org".into(),
        short_id: "t0".into(),
        cipher: Cipher::default(),
        kms_key_id: "fake-master".into(),
        convergence_secret_wrapped: vec![1; 32],
        locator_secret_wrapped: vec![2; 32],
        object_secret_wrapped: vec![3; 32],
        quota_bytes: None,
        created_at: at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn dropped_transaction_rolls_back() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        {
            let mut tx = world.uow.begin().await.unwrap();
            tx.tree()
                .delete_subtree(world.tenant(), root.id)
                .await
                .unwrap();
        }
        assert!(world.uow.state().await.tree.nodes.contains_key(&root.id));
    }

    #[tokio::test]
    async fn committed_transaction_persists() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let mut tx = world.uow.begin().await.unwrap();
        tx.tree()
            .delete_subtree(world.tenant(), root.id)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert!(!world.uow.state().await.tree.nodes.contains_key(&root.id));
    }

    /// Sentinel for the `test-rebac-authz` CI job: with `RUSTDRIVE_TEST_AUTHZ=rebac` the world's
    /// `AuthzPort` must ask the graph, or that job silently tests the phase-1 rule again.
    #[tokio::test]
    async fn the_env_picks_the_authz_backend_of_every_world() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let level = world
            .services
            .authz
            .node_access(&world.ctx("alice"), root.id)
            .await
            .unwrap();
        assert_eq!(level, Some(rustdrive_domain::Access::Manage));
        let asked_the_graph = world.graph.calls() > 0;
        assert_eq!(asked_the_graph, TestAuthz::from_env() == TestAuthz::Rebac);
    }

    #[test]
    fn paging_walks_every_item_once() {
        let items: Vec<u32> = (0..250).collect();
        let mut seen = Vec::new();
        let mut page = PageRequest::first(100);
        loop {
            let p = paginate(items.clone(), &page);
            seen.extend(p.items);
            match p.next {
                Some(c) => page = PageRequest::after(c, 100),
                None => break,
            }
        }
        assert_eq!(seen, items);
    }
}
