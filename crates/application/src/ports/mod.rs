//! Ports: one narrow trait per file (decision D1, streams.md section 1).
//!
//! Two kinds:
//! - **Transactional repositories** (`*_repo`, `version_*`, `event_*`, `job_queue`,
//!   `idempotency_store`, `relationship_outbox`, `rebac_backfill`, `share_index`,
//!   `group_repo`, `member_directory`, `metadata_*`, `label_repo`, `annotation_repo`,
//!   `comment_repo`, `webhook_*`, `hook_*_repo`, `egress_settings_repo`, and phase 6's
//!   `ipfs_pin_repo`, `remote_pinning_settings_repo`, `arweave_archive_repo`, `credits_repo`,
//!   `confirmation_token_repo`, `anchoring_settings_repo`, `audit_anchor_repo`, `site_repo`,
//!   `site_snapshot_repo`, `retention_repo`, `retention_due`, `legal_hold_repo`,
//!   `thumbnail_repo`, `insight_repo`, `ai_consent_repo`, `ai_usage_repo`): methods take
//!   `&mut self` and run inside one database transaction, reached through [`crate::uow::Tx`]. Every method
//!   takes the [`TenantId`] it acts on, except the few cross-tenant work lists of singletons
//!   and the token lookups of public links, which say so.
//! - **Services** (`blob_store`, `kms`, `auth`, `authz`, `rebac`, `event_bus`, `rate_limiter`,
//!   `virus_scan`, `audit_log`, `singleton_lock`, `hook_runner`, `egress_client`, `clock`,
//!   `id_gen`, `health`, phase 6's `ipfs`, `remote_pinning` and `arweave`, phase 7's
//!   `wal_positions`, the thumbnails' `thumbnail_renderer`,
//!   the AI pipeline's `model_gateway`, `search_index`, `schema_validator`):
//!   shared `Arc<dyn ..>` objects outside any transaction.
//!
//! Each trait has one Postgres (or other) adapter in its own file, and an in-memory fake in
//! `crate::fakes` (feature `fakes`).
//!
//! [`TenantId`]: rustdrive_domain::TenantId

pub mod annotation_repo;
pub mod audit_log;
pub mod auth;
pub mod authz;
pub mod blob_repo;
pub mod blob_store;
pub mod clock;
pub mod comment_repo;
pub mod drive_repo;
pub mod event_bus;
pub mod event_reader;
pub mod event_writer;
pub mod file_request_repo;
pub mod group_repo;
pub mod health;
pub mod hook_runner;
pub mod id_gen;
pub mod idempotency_store;
pub mod job_queue;
pub mod kms;
pub mod label_repo;
pub mod member_directory;
pub mod metadata_repo;
pub mod metadata_schema_repo;
pub mod page;
pub mod permission_repo;
pub mod rate_limiter;
pub mod rebac;
pub mod rebac_backfill;
pub mod relationship_outbox;
pub mod schema_validator;
pub mod search_index;
pub mod share_index;
pub mod share_link_repo;
pub mod singleton_lock;
pub mod star_repo;
pub mod tenant_directory;
pub mod tenant_mover;
// Phase 8 (tenant moves, decision T16).
pub mod shard_move_control;
pub mod tenant_moves;
// tui-console: the read-only operator API (K13).
pub mod operator_catalog;
pub mod shard_reports;
// Phase 9 (online tenant moves, decisions L1–L13).
pub mod tenant_replicator;
// Phase 9 (online tenant moves, decision L15).
pub mod move_verifier;
pub mod tenant_repo;
pub mod tree_repo;
pub mod upload_repo;
pub mod version_history;
pub mod version_writer;
pub mod virus_scan;
// Phase 4a (S3 and WebDAV, decision C3 of D-4a.6).
pub mod bucket_alias_repo;
pub mod credential_authenticator;
pub mod credential_store;
pub mod dav_lock_repo;
pub mod multipart_repo;
pub mod object_key_index;
pub mod role_directory;
// Phase 5 (events, webhooks and upload hooks).
pub mod egress_client;
pub mod egress_settings_repo;
pub mod hook_binding_repo;
pub mod hook_component_repo;
pub mod hook_run_repo;
pub mod webhook_delivery_repo;
pub mod webhook_repo;
// Phase 6 (decentralized storage and publishing, decisions C5, C9, C10 and C22).
pub mod anchoring_settings_repo;
pub mod arweave;
pub mod arweave_archive_repo;
pub mod audit_anchor_repo;
pub mod confirmation_token_repo;
pub mod credits_repo;
pub mod ipfs;
pub mod ipfs_pin_repo;
pub mod remote_pinning;
pub mod remote_pinning_settings_repo;
pub mod site_repo;
pub mod site_snapshot_repo;
// Phase 7 (read replicas, decision S7).
pub mod wal_positions;
// Quotas and usage metering (decisions Q9 and Q10).
pub mod quota_repo;
pub mod usage_repo;
// Quotas and usage metering: the usage endpoints (decision Q15).
pub mod usage_reports;
// Quotas group 3: plan sync and reconcile (Q3, Q12, Q17).
pub mod entitlement_directory;
pub mod usage_reconcile;
// Retention and legal hold (change `retention-legal-hold-worm`).
pub mod legal_hold_repo;
pub mod retention_due;
pub mod retention_repo;
// Thumbnails (change `thumbnails-previews`).
pub mod thumbnail_renderer;
pub mod thumbnail_repo;
// The AI metadata pipeline (change `ai-metadata-pipeline`).
pub mod ai_consent_repo;
pub mod ai_usage_repo;
pub mod insight_repo;
pub mod model_gateway;

pub use annotation_repo::{AnnotationFilter, AnnotationRepo};
pub use audit_log::AuditLog;
pub use auth::AuthPort;
pub use authz::AuthzPort;
pub use blob_repo::BlobRepo;
pub use blob_store::BlobStore;
pub use clock::Clock;
pub use comment_repo::{CommentRepo, Thread};
pub use drive_repo::DriveRepo;
pub use event_bus::{EventBus, Wake, Wakeups};
pub use event_reader::EventReader;
pub use event_writer::EventWriter;
pub use file_request_repo::FileRequestRepo;
pub use group_repo::GroupRepo;
pub use health::HealthProbe;
pub use hook_runner::{
    AnnotationWrite, ComponentInfo, ComponentSource, FileInfo, HookHost, HookLimits, HookRun,
    HookRunner, LogLine, NoHooksRole, RunReport,
};
pub use id_gen::IdGen;
pub use idempotency_store::IdempotencyStore;
pub use job_queue::JobQueue;
pub use kms::Kms;
pub use label_repo::{DetachedNode, LabelRepo};
pub use member_directory::MemberDirectory;
pub use metadata_repo::MetadataRepo;
pub use metadata_schema_repo::MetadataSchemaRepo;
pub use page::{Page, PageCursor, PageRequest};
pub use permission_repo::PermissionRepo;
pub use rate_limiter::{RateKey, RateLimiter};
pub use rebac::{Decision, LookupPage, RebacError, RebacPort, ResourcePage};
pub use rebac_backfill::{BackfillProgress, BackfillStep, NodeLink, RebacBackfillRepo};
pub use relationship_outbox::{
    Lease, LeaseToken, OutboxClaim, OutboxEntry, OutboxId, OutboxState, RelationshipOutbox,
};
pub use schema_validator::SchemaValidator;
pub use search_index::{
    SearchCursor, SearchIndex, SearchOrder, SearchOrderKey, SearchScope, SortValue,
};
pub use share_index::{ShareEntry, ShareIndex};
pub use share_link_repo::ShareLinkRepo;
pub use singleton_lock::SingletonLock;
pub use star_repo::StarRepo;
pub use tenant_repo::TenantRepo;
pub use tree_repo::TreeRepo;
pub use upload_repo::UploadRepo;
pub use version_history::VersionHistory;
pub use version_writer::VersionWriter;
pub use virus_scan::{ScanVerdict, VirusScanPort};
// Phase 4a.
pub use bucket_alias_repo::BucketAliasRepo;
pub use credential_authenticator::{CredentialAuthenticator, Presented};
pub use credential_store::{CredentialStore, StoredCredential, StoredSecret};
pub use dav_lock_repo::DavLockRepo;
pub use multipart_repo::{MultipartPart, MultipartRepo, MultipartUpload};
pub use object_key_index::{KeyEntry, KeyQuery, ObjectKeyIndex};
pub use role_directory::{RoleDirectory, RoleGrant};
// Phase 5.
pub use egress_client::{
    EgressClient, EgressError, EgressLimits, EgressMethod, EgressRequest, EgressResponse,
    EgressStreamRequest,
};
pub use egress_settings_repo::EgressSettingsRepo;
pub use hook_binding_repo::{BoundHook, HookBindingRepo};
pub use hook_component_repo::HookComponentRepo;
pub use hook_run_repo::HookRunRepo;
pub use webhook_delivery_repo::{DeliveryLogEntry, WebhookDeliveryRepo};
pub use webhook_repo::WebhookRepo;
// Phase 6.
pub use anchoring_settings_repo::AnchoringSettingsRepo;
pub use arweave::{
    ArweavePort, DataItem, ItemData, ItemPage, ItemQuery, ItemRef, ItemStatus, ManifestOptions,
    SiteItem, SiteSubmission, Submission, Tag,
};
pub use arweave_archive_repo::ArweaveArchiveRepo;
pub use audit_anchor_repo::AuditAnchorRepo;
pub use confirmation_token_repo::ConfirmationTokenRepo;
pub use credits_repo::CreditsRepo;
pub use ipfs::{AddOptions, DirectoryEntry, IpfsKey, IpfsNodeInfo, IpfsPinStatus, IpfsPort};
pub use ipfs_pin_repo::IpfsPinRepo;
pub use remote_pinning::{RemotePin, RemotePinningPort, RemoteService};
pub use remote_pinning_settings_repo::RemotePinningSettingsRepo;
pub use site_repo::SiteRepo;
pub use site_snapshot_repo::SiteSnapshotRepo;

pub use wal_positions::WalPositions;
// Quotas and usage metering.
pub use entitlement_directory::{DirectoryError, Entitlement, EntitlementDirectory};
pub use quota_repo::{InitialPlan, QuotaRepo, TenantQuota};
pub use quota_repo::{SyncHealth, SyncedPlan};
pub use usage_reconcile::{
    Figures, Measured, Measurement, UsageReconcileReader, UsageSnapshotRepo,
};
pub use usage_repo::{Counters, TenantUsage, UsageDelta, UsageOutcome, UsageRepo};
pub use usage_reports::{DailyUsage, UsageReports, UserSort};
// Retention and legal hold.
pub use legal_hold_repo::{Departure, HoldSummary, LegalHoldRepo};
pub use retention_due::{DueContent, ExpiredTrash, PrunableFiles, RetentionDue, TrashRule};
pub use retention_repo::{
    DeletionScope, NewPolicyRevision, RetentionRepo, ScopePolicy, TenantRetention,
};
// Thumbnails.
pub use thumbnail_renderer::{
    MAX_MODEL_PICTURE_BYTES, MAX_THUMBNAIL_BYTES, MODEL_PICTURE_SIZE, RenderedThumbnail, Rendering,
    ThumbnailRenderer,
};
pub use thumbnail_repo::ThumbnailRepo;
// The AI metadata pipeline.
pub use ai_consent_repo::AiConsentRepo;
pub use ai_usage_repo::{AiDailyUsage, AiUsageRepo};
pub use insight_repo::InsightRepo;
pub use model_gateway::{
    EmbedBatch, Embeddings, GatewayError, ModelAnswer, ModelContent, ModelGateway, ModelOperation,
    ModelPicture, OutputBudget, TokenUsage,
};
