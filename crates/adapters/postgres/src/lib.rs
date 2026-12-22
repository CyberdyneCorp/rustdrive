//! PostgreSQL adapter: connection pool, embedded migrations, the readiness probe and the
//! transactional repositories behind [`rustdrive_application::uow::Tx`].
//!
//! Layout (streams.md section 1): one file per port, each holding the single
//! `impl <Port> for PgTx` block. `PgTx` implements every `Tx` accessor; none has a default.

pub mod catalog;
mod db;
mod error;
mod reads;
// Phase 8: the tenant mover.
pub mod moves;
mod tx;

// Phase 8: test-only instruments (feature `testing`).
#[cfg(feature = "testing")]
pub mod testing;

mod anchoring_settings;
mod annotations;
mod arweave_archives;
mod audit;
mod audit_anchors;
mod audit_verify_progress;
mod blob_holds;
mod blobs;
mod bucket_aliases;
mod comments;
mod confirmation_tokens;
mod credentials;
mod credits;
mod dav_locks;
mod drives;
mod egress_settings;
mod event_bus;
mod events_read;
mod events_write;
mod file_requests;
mod groups;
mod hook_bindings;
mod hook_components;
mod hook_runs;
mod idempotency;
mod ipfs_heartbeats;
mod ipfs_pins;
mod jobs;
mod labels;
// Retention and legal hold.
mod legal_holds;
mod members;
mod metadata;
mod metadata_schemas;
pub mod migrate_guard;
mod nodes;
mod object_keys;
mod outbox;
mod permissions;
mod quotas;
mod rate_limits;
mod rebac_backfill;
mod remote_pinning;
// Phase 7.
mod replica;
// Phase 8.
mod residency;
mod retention;
mod retention_due;
mod s3_multipart;
mod search;
mod share_index;
// Phase 8: the operator commands' view of a shard.
pub mod shard_admin;
mod share_links;
// Phase 8: per-shard readiness (W2-RUNTIME).
pub mod shard_probe;
mod singleton;
mod site_snapshots;
mod sites;
mod stars;
mod tenants;
// Thumbnails.
mod ai;
mod thumbnails;
mod uploads;
mod usage;
mod usage_reports;
// Quotas: the reconcile's reads and the daily snapshots.
mod usage_reconcile;
mod versions_read;
mod versions_write;
// Phase 5.
mod webhook_deliveries;
mod webhooks;

pub use audit::PgAuditLog;
pub use audit_verify_progress::PgAuditVerifyProgress;
pub use blob_holds::PgBlobHolds;
mod authz;

pub use authz::PgAuthz;
pub use db::{Database, DbError, DbSettings, MIGRATOR, SchemaStatus, ShardIdentity};
pub use event_bus::PgEventBus;
pub use ipfs_heartbeats::{
    HEARTBEAT_INTERVAL, IpfsHeartbeat, IpfsTopologyProbe, PgIpfsHeartbeats, SEEN_WINDOW,
    topology_problem,
};
pub use rate_limits::PgRateLimiter;
pub use replica::{POLL_INTERVAL, PgWalPositions, RETRY_AFTER, ReplicaPool, register_reads};
pub use search::PgSearchIndex;
pub use singleton::{PgSingletonGuard, PgSingletonLock};
pub use tx::{PgTenantUnitOfWork, PgTx, PgUnitOfWork};
pub use usage_reconcile::PgUsageReconcileReader;
