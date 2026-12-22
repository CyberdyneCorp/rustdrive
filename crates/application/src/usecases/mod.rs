//! Use cases, one module per area. Every interface (REST now; S3, WebDAV, MCP, CLI later)
//! calls these, so authorization, events, encryption and the tree invariants apply everywhere.
//!
//! A use case takes `&Services`, the caller's [`RequestContext`](crate::context::RequestContext)
//! and a command, and returns domain values. It checks access through [`access`] before it
//! begins a transaction.

pub mod access;
pub mod annotations;
pub mod changes;
pub mod comments;
pub mod download;
pub mod drives;
pub mod file_requests;
pub mod keys;
pub mod labels;
pub mod links;
pub mod metadata;
pub mod metadata_schemas;
pub mod retention_policies;
pub mod search;
pub mod sharing;
pub mod subjects;
pub mod tenancy;
pub mod thumbnails;
pub mod tree;
pub mod upload;
pub mod versions;
pub mod virus_scan;
// Phase 4a (S3 and WebDAV).
pub mod access_keys;
pub mod bucket_aliases;
pub mod dav_locks;
pub mod locks;
pub mod object_paths;
pub mod s3_multipart;
// Phase 5 (events, webhooks and upload hooks).
pub mod egress;
pub mod hooks;
pub mod webhooks;
// Phase 6 (decentralized storage and publishing).
pub mod anchoring;
pub mod arweave;
pub mod credits;
pub mod ipfs;
pub mod sites;
// Quotas and usage metering (decision Q15).
pub mod usage;
// Retention and legal hold.
pub mod legal_holds;
// AI insights.
pub mod ai;

use std::sync::Arc;
use std::time::Duration;

use rustdrive_domain::DepthLimit;

use crate::audit::VerifyPolicy;
use crate::content::ContentKeys;
use crate::outbox::Relationships;
use crate::ports::{
    AuditLog, AuthzPort, BlobStore, Clock, HookRunner, IdGen, Kms, RateLimiter, SchemaValidator,
    SearchIndex,
};
use crate::tenancy::RoutingKeys;
use crate::uow::UnitOfWork;
use file_requests::FileRequestSettings;
use metadata::MetadataSettings;
use search::SearchSettings;

/// Behavior settings the use cases need (from the `drive`, `upload`, `changes`, `api`, `audit`,
/// `kms`, `file_requests`, `metadata`, `search`, `hooks`, `webhooks` and `sites` config sections).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// Folder levels allowed below a drive root.
    pub max_depth: DepthLimit,
    /// How long trashed nodes are kept before the purge deletes them.
    pub trash_retention: Duration,
    /// Nodes a permanent delete, an empty-trash or the trash purge removes per transaction
    /// (phase 9, L16): a larger subtree is deleted in parts.
    pub delete_part_nodes: u16,
    /// Largest simple (single-request) upload.
    pub simple_upload_max_bytes: u64,
    /// Largest resumable (tus) upload, advertised as `Tus-Max-Size`.
    pub upload_max_bytes: u64,
    /// How long an unfinished tus upload lives.
    pub upload_expiry: Duration,
    /// How long events stay readable through the change feed.
    pub event_retention: Duration,
    /// How long an `Idempotency-Key` response is replayed.
    pub idempotency_ttl: Duration,
    /// Checkpoint coverage and trusted signing keys for audit verification.
    pub audit_verify: VerifyPolicy,
    /// Share-link URLs, lifetimes and rate limits.
    pub links: links::LinkSettings,
    /// Deployment-wide caps and rate limits of file requests.
    pub file_requests: FileRequestSettings,
    /// The metadata document size limit.
    pub metadata: MetadataSettings,
    /// Search batches, batch cap and scope size.
    pub search: SearchSettings,
    /// Upload hook limits (phase 5).
    pub hooks: hooks::HookSettings,
    /// Webhook dispatch and failure window (phase 5).
    pub webhooks: webhooks::WebhookSettings,
    /// The sites domain, snapshot limits and reserved slugs of site publishing (phase 6).
    pub sites: sites::publish::SiteSettings,
    /// The plan table and level policy of storage quotas.
    pub quotas: crate::quota::QuotaSettings,
    /// Policy delays, the clock guard, the pause and the pruning interval of retention.
    pub retention: crate::retention::RetentionSettings,
    /// Whether thumbnails are on, and the limits of a decode.
    pub thumbnails: crate::thumbnails::ThumbnailSettings,
    /// Whether AI insights are on, for which provider, and their limits.
    pub ai: crate::insights::AiSettings,
}

impl Settings {
    /// Default of [`Self::delete_part_nodes`]: small enough that a part commits well inside an
    /// online move's 500 ms fence lock wait (`postgres/tests/tenant_uow.rs`).
    pub const DELETE_PART_NODES: u16 = 500;
}

impl Default for Settings {
    fn default() -> Self {
        const DAY: u64 = 24 * 60 * 60;
        Self {
            max_depth: DepthLimit::DEFAULT,
            trash_retention: Duration::from_secs(30 * DAY),
            delete_part_nodes: Self::DELETE_PART_NODES,
            simple_upload_max_bytes: 32 * 1024 * 1024,
            upload_max_bytes: 1024 * 1024 * 1024 * 1024,
            upload_expiry: Duration::from_secs(DAY),
            event_retention: Duration::from_secs(30 * DAY),
            idempotency_ttl: Duration::from_secs(DAY),
            audit_verify: VerifyPolicy::default(),
            links: links::LinkSettings::default(),
            file_requests: FileRequestSettings::default(),
            metadata: MetadataSettings::default(),
            search: SearchSettings::default(),
            hooks: hooks::HookSettings::default(),
            webhooks: webhooks::WebhookSettings::default(),
            sites: sites::publish::SiteSettings::default(),
            quotas: crate::quota::QuotaSettings::default(),
            retention: crate::retention::RetentionSettings::default(),
            thumbnails: crate::thumbnails::ThumbnailSettings::default(),
            ai: crate::insights::AiSettings::default(),
        }
    }
}

/// Every port a request-serving use case may need. Transactional repositories are reached
/// through `uow`.
#[derive(Debug, Clone)]
pub struct Services {
    pub uow: Arc<dyn UnitOfWork>,
    pub authz: Arc<dyn AuthzPort>,
    pub blobs: Arc<dyn BlobStore>,
    pub kms: Arc<dyn Kms>,
    /// Tenant keys through `kms`, cached per process (one instance shared by every request).
    pub keys: ContentKeys,
    pub audit: Arc<dyn AuditLog>,
    pub hooks: Arc<dyn HookRunner>,
    pub clock: Arc<dyn Clock>,
    pub ids: Arc<dyn IdGen>,
    /// Delivers the relationship writes use cases enqueue (design D-2.4).
    pub relationships: Relationships,
    /// Limits on anonymous actions: link passwords, file-request uploads (design D-2.6).
    pub rate_limiter: Arc<dyn RateLimiter>,
    /// Search candidates (design D-3.4): `PgSearchIndex` in production.
    pub search: Arc<dyn SearchIndex>,
    /// JSON Schema validation of metadata documents: `JsonSchemaValidator` in production.
    pub schemas: Arc<dyn SchemaValidator>,
    /// The catalog's routing keys of share links, file requests, access keys and site slugs
    /// (phase 8, T7); [`RoutingKeys::local`] without a catalog. The tenant router sets it.
    pub routes: RoutingKeys,
    pub settings: Settings,
}
