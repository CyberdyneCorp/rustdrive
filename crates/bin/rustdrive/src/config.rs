//! Layered configuration: defaults, then an optional TOML file, then `RUSTDRIVE_*` environment
//! variables (`__` separates sections, e.g. `RUSTDRIVE_API__LISTEN`).
//!
//! Secrets come only from the environment or from files named by `*_file` settings, never from the
//! TOML file itself and never from command-line arguments.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use figment::Figment;
use figment::providers::{Env, Format, Toml};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, Serializer};

use rustdrive_application::Settings;
use rustdrive_application::audit::{CheckpointPolicy, DEFAULT_BATCH, VerifyPolicy};
use rustdrive_application::usecases::changes::watch::WatchSettings;
use rustdrive_application::usecases::file_requests::FileRequestSettings;
use rustdrive_application::usecases::links::{LinkSettings, PasswordChecks};
use rustdrive_application::usecases::metadata::MetadataSettings;
use rustdrive_application::usecases::search::SearchSettings;
use rustdrive_domain::metadata::MAX_DOC_BYTES;
use rustdrive_domain::{DepthLimit, Rate};

use crate::roles::{Role, RoleSet};

// Phase 4a: the protocol endpoints and their credentials (decision C18 of D-4a.6).
mod access_keys;
mod dav;
mod s3;

pub use access_keys::AccessKeysConfig;
pub use dav::DavConfig;
pub use s3::S3Config;
pub mod mcp;

// Phase 5: upload hooks, webhooks and the egress guard (decision C22).
mod egress;
mod hooks;
mod webhooks;

pub use egress::EgressConfig;
pub use hooks::HooksConfig;
pub use webhooks::WebhooksConfig;

use mcp::McpConfig;

// Phase 6: IPFS, Arweave, the sites role and publishing confirmations (decision C26).
mod arweave;
mod ipfs;
mod publishing;
mod sites;

pub use arweave::{ArweaveConfig, ArweaveMode};
pub use ipfs::{IpfsConfig, IpfsMode};
pub use publishing::PublishingConfig;
pub use sites::SitesConfig;

// Phase 7: blob GC, read replicas and the lock pool, tracing and error reports (S3, S7, S8,
// S13).
pub mod gc;
mod replica;
mod telemetry;

pub use gc::GcConfig;

// Phase 8: the catalog and the shards, per-shard workers, placement and tenant moves (T15).
mod shards;
// Phase 9: the online tenant move (L22).
mod online_moves;

pub use online_moves::OnlineMoveConfig;

// tui-console: the read-only operator API (K7, K11).
mod operator;

pub use operator::OperatorConfig;

// Quotas and usage metering (change `quotas-usage-metering`, Q20).
mod quotas;

pub use quotas::{PlanSource, QuotasConfig, UsageConfig};

// Retention and legal hold (change `retention-legal-hold-worm`).
mod retention;

pub use retention::RetentionConfig;

// Thumbnails (change `thumbnails-previews`).
mod thumbnails;

pub use thumbnails::ThumbnailsConfig;

// AI insights (change `ai-metadata-pipeline`).
mod ai;

pub use ai::AiConfig;

pub use shards::{
    CatalogConfig, MoveConfig, ShardConfig, ShardConnection, TenancyConfig, WorkerConfig,
};

/// Settings that hold secrets. They may not appear in the TOML file.
const SECRET_KEYS: &[&str] = &[
    "database.url",
    "database.audit_url",
    "blob.secret_access_key",
    "api.signing_key",
    "identity.introspection_client_secret",
    "kms.vault_token",
    "authz.pyloros.client_secret",
    "hooks.token",
    "ipfs.cluster_token",
    "database.replica_url",
    "observability.sentry_dsn",
    "database.catalog.url",
    "ai.api_key",
];

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub api: ApiConfig,
    pub database: DatabaseConfig,
    pub blob: BlobConfig,
    pub identity: IdentityConfig,
    pub kms: KmsConfig,
    pub drive: DriveConfig,
    pub upload: UploadConfig,
    pub changes: ChangesConfig,
    pub jobs: JobsConfig,
    pub audit: AuditConfig,
    pub authz: AuthzConfig,
    pub links: LinksConfig,
    pub file_requests: FileRequestsConfig,
    pub metadata: MetadataConfig,
    pub search: SearchConfig,
    pub virus_scan: VirusScanConfig,
    pub observability: ObservabilityConfig,
    pub shutdown: ShutdownConfig,
    pub log: LogConfig,
    pub s3: S3Config,
    pub dav: DavConfig,
    pub access_keys: AccessKeysConfig,
    pub mcp: McpConfig,
    pub hooks: HooksConfig,
    pub webhooks: WebhooksConfig,
    pub egress: EgressConfig,
    pub ipfs: IpfsConfig,
    pub arweave: ArweaveConfig,
    pub sites: SitesConfig,
    pub publishing: PublishingConfig,
    pub gc: GcConfig,
    pub worker: WorkerConfig,
    pub tenancy: TenancyConfig,
    #[serde(rename = "move")]
    pub moves: MoveConfig,
    pub operator: OperatorConfig,
    pub quotas: QuotasConfig,
    pub usage: UsageConfig,
    pub retention: RetentionConfig,
    pub thumbnails: ThumbnailsConfig,
    pub ai: AiConfig,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ApiConfig {
    pub listen: SocketAddr,
    /// Upper bound for one readiness probe, in milliseconds.
    pub probe_timeout_ms: u64,
    /// HMAC key for page tokens and change-feed cursors; every api node must share it.
    #[serde(serialize_with = "redacted")]
    pub signing_key: Option<SecretString>,
    pub signing_key_file: Option<PathBuf>,
    /// How long a stored `Idempotency-Key` response is replayed.
    pub idempotency_ttl_hours: u64,
    /// Origins (`scheme://host[:port]`) of a web app served from another origin; empty sends
    /// no CORS headers.
    pub cors_allowed_origins: Vec<String>,
    /// Reverse proxies (IP addresses or CIDR blocks) whose `X-Forwarded-For` names the client
    /// for the per-IP limits of the public routes; empty trusts no proxy.
    pub trusted_proxies: Vec<String>,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([0, 0, 0, 0], 8080)),
            probe_timeout_ms: 2000,
            signing_key: None,
            signing_key_file: None,
            idempotency_ttl_hours: 24,
            cors_allowed_origins: Vec::new(),
            trusted_proxies: Vec::new(),
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct DatabaseConfig {
    #[serde(serialize_with = "redacted")]
    pub url: Option<SecretString>,
    pub url_file: Option<PathBuf>,
    /// Connection of the audit writer, whose role alone may append to `audit_log` (decision
    /// A3). Defaults to `url`, which is enough in development.
    #[serde(serialize_with = "redacted")]
    pub audit_url: Option<SecretString>,
    pub audit_url_file: Option<PathBuf>,
    pub max_connections: u32,
    /// A streaming replica for listings and metadata reads (phase 7, S7); unset, every read
    /// goes to the primary.
    #[serde(serialize_with = "redacted")]
    pub replica_url: Option<SecretString>,
    pub replica_url_file: Option<PathBuf>,
    /// How long a read carrying a consistency token waits for the replica to catch up before
    /// it reads the primary.
    pub replica_max_wait_ms: u64,
    /// Size of the pool that holds singleton locks, apart from `max_connections` (S3c).
    pub lock_connections: u32,
    /// The catalog database (phase 8, T2); unset, it lives in shard `s0`'s database.
    pub catalog: CatalogConfig,
    /// The shards by ID (phase 8, T15), instead of the single-database settings above.
    pub shards: BTreeMap<String, ShardConfig>,
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        Self {
            url: None,
            url_file: None,
            audit_url: None,
            audit_url_file: None,
            // Job slots, the `LISTEN` connection, the audit writer's tick and requests: the
            // singleton locks have their own pool. `wiring::jobs` tests the sizing.
            max_connections: 24,
            replica_url: None,
            replica_url_file: None,
            replica_max_wait_ms: 200,
            // A leading singleton keeps its connection: a worker runs 19 with phase 7 and a
            // ReBAC backend, plus the audit writer's (`audit.writer`).
            lock_connections: 32,
            catalog: CatalogConfig::default(),
            shards: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct BlobConfig {
    pub endpoint: Option<String>,
    pub region: String,
    pub bucket: String,
    pub access_key_id: Option<String>,
    #[serde(serialize_with = "redacted")]
    pub secret_access_key: Option<SecretString>,
    pub secret_access_key_file: Option<PathBuf>,
    pub force_path_style: bool,
    pub allow_http: bool,
}

impl Default for BlobConfig {
    fn default() -> Self {
        Self {
            endpoint: None,
            region: "us-east-1".into(),
            bucket: "rustdrive".into(),
            access_key_id: None,
            secret_access_key: None,
            secret_access_key_file: None,
            force_path_style: true,
            allow_http: false,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct IdentityConfig {
    /// OpenID issuer URL of Pyloros.
    pub issuer: Option<String>,
    /// Required `aud` of access tokens.
    pub audience: String,
    /// Pyloros client whose roles are Rustdrive's (`<id>:admin` maps to `rustdrive:admin`).
    pub roles_client_id: Option<String>,
    /// How long the JWKS is cached before a refresh (an unknown `kid` refreshes at once).
    pub jwks_cache_seconds: u64,
    /// Tolerated clock difference when checking `exp` and `nbf`.
    pub clock_skew_seconds: u64,
    /// Client used for token introspection, the fallback when local verification is impossible.
    pub introspection_client_id: Option<String>,
    #[serde(serialize_with = "redacted")]
    pub introspection_client_secret: Option<SecretString>,
    pub introspection_client_secret_file: Option<PathBuf>,
    /// The public OAuth client the CLI and TUI sign in as, published in the api role's
    /// protected-resource document (phase 4b C10).
    pub cli_client_id: Option<String>,
    /// The api role's public URL, such as `https://drive.example.com`: the `resource` of its
    /// protected-resource document. Without it the document is not served.
    pub resource_url: Option<String>,
}

impl Default for IdentityConfig {
    fn default() -> Self {
        Self {
            issuer: None,
            audience: "rustdrive".into(),
            roles_client_id: None,
            jwks_cache_seconds: 300,
            clock_skew_seconds: 30,
            introspection_client_id: None,
            introspection_client_secret: None,
            introspection_client_secret_file: None,
            cli_client_id: None,
            resource_url: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum KmsBackend {
    /// A master key in a local file. Development and tests only.
    #[default]
    LocalFile,
    /// The transit engine of `HashiCorp` Vault or `OpenBao`.
    VaultTransit,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct KmsConfig {
    pub backend: KmsBackend,
    /// Master key that wraps tenant KEKs and secrets.
    pub key_id: String,
    /// Ed25519 key that signs audit checkpoints.
    pub signing_key_id: String,
    /// `local-file`: the master key file.
    pub local_key_file: Option<PathBuf>,
    /// `vault-transit`: Vault address.
    pub vault_addr: Option<String>,
    /// `vault-transit`: mount path of the transit engine.
    pub vault_mount: String,
    #[serde(serialize_with = "redacted")]
    pub vault_token: Option<SecretString>,
    pub vault_token_file: Option<PathBuf>,
}

impl Default for KmsConfig {
    fn default() -> Self {
        Self {
            backend: KmsBackend::LocalFile,
            key_id: "rustdrive-master".into(),
            signing_key_id: "rustdrive-audit".into(),
            local_key_file: None,
            vault_addr: None,
            vault_mount: "transit".into(),
            vault_token: None,
            vault_token_file: None,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct DriveConfig {
    /// Folder levels allowed below a drive root (Pyloros checks stop at 16 hops).
    pub max_depth: u16,
    /// Days a trashed item is kept before the purge deletes it.
    pub trash_retention_days: u64,
}

impl Default for DriveConfig {
    fn default() -> Self {
        Self {
            max_depth: 14,
            trash_retention_days: 30,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct UploadConfig {
    /// Largest simple upload (`POST /v1/files?uploadType=media`); 413 above.
    pub simple_max_bytes: u64,
    /// Largest tus upload (`Tus-Max-Size`).
    pub max_bytes: u64,
    /// Hours an unfinished tus upload lives before the expiry job removes it.
    pub expiry_hours: u64,
}

impl Default for UploadConfig {
    fn default() -> Self {
        Self {
            simple_max_bytes: 32 * 1024 * 1024,
            max_bytes: 1024 * 1024 * 1024 * 1024,
            expiry_hours: 24,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ChangesConfig {
    /// Days events stay readable through the change feed; older cursors get 410.
    pub retention_days: u64,
    /// Seconds between keep-alive comments on an idle `GET /v1/changes/watch` stream.
    pub watch_keepalive_seconds: u64,
    /// Open watch streams per user on one api node; more get 429.
    pub watch_max_streams_per_principal: u32,
    /// Seconds before a watch stream closes and the client reconnects.
    pub watch_max_seconds: u64,
}

impl Default for ChangesConfig {
    fn default() -> Self {
        Self {
            retention_days: 30,
            watch_keepalive_seconds: 20,
            watch_max_streams_per_principal: 10,
            watch_max_seconds: 900,
        }
    }
}

impl ChangesConfig {
    /// The `GET /v1/changes/watch` settings.
    pub fn watch_settings(&self) -> WatchSettings {
        WatchSettings {
            keepalive: Duration::from_secs(self.watch_keepalive_seconds),
            max_streams_per_principal: self.watch_max_streams_per_principal,
            max_duration: Duration::from_secs(self.watch_max_seconds),
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct JobsConfig {
    /// Jobs one worker process runs at once.
    pub concurrency: u32,
    /// How long a claimed job is leased before another worker may take it.
    pub lease_seconds: u64,
    /// Pause between polls when the queue is empty.
    pub poll_interval_ms: u64,
    /// Attempts before a job is dead-lettered, for kinds without their own limit.
    pub max_attempts: u32,
    /// Per-kind limits that replace the defaults set in code, by job kind.
    pub kinds: BTreeMap<String, JobKindConfig>,
}

/// `jobs.kinds.<kind>`: limits of one job kind.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct JobKindConfig {
    /// Cluster-wide cap on the kind's running jobs.
    pub max_running: Option<u32>,
    /// Attempts before a job of the kind is dead-lettered.
    pub max_attempts: Option<u32>,
}

impl Default for JobsConfig {
    fn default() -> Self {
        Self {
            concurrency: 4,
            lease_seconds: 60,
            poll_interval_ms: 1000,
            max_attempts: 5,
            kinds: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct AuditConfig {
    /// A signed checkpoint is written after this many new entries of a tenant, or after
    /// `checkpoint_every_seconds`, whichever comes first.
    pub checkpoint_every_entries: u64,
    pub checkpoint_every_seconds: u64,
    /// Former `kms.signing_key_id` values whose checkpoints verification still accepts.
    pub retired_signing_key_ids: Vec<String>,
}

impl Default for AuditConfig {
    fn default() -> Self {
        Self {
            checkpoint_every_entries: 1000,
            checkpoint_every_seconds: 300,
            retired_signing_key_ids: Vec::new(),
        }
    }
}

/// Where authorization decisions come from (decision B1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuthzBackend {
    /// The phase-1 drive-membership tables; no sharing. Development without Pyloros only,
    /// removed at the phase-2 exit gate.
    #[default]
    Postgres,
    /// The Pyloros ReBAC graph.
    Pyloros,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct AuthzConfig {
    pub backend: AuthzBackend,
    /// How long a ReBAC decision is cached on one node (decision B7); 0 disables the cache.
    pub cache_ttl_seconds: u64,
    pub pyloros: PylorosAuthzConfig,
}

impl Default for AuthzConfig {
    fn default() -> Self {
        Self {
            backend: AuthzBackend::Postgres,
            cache_ttl_seconds: 5,
            pyloros: PylorosAuthzConfig::default(),
        }
    }
}

/// `authz.pyloros`: the ReBAC API of Pyloros, used when `authz.backend = "pyloros"`.
#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PylorosAuthzConfig {
    /// Base URL of the ReBAC API.
    pub url: Option<String>,
    /// Confidential client whose client-credentials token calls the ReBAC API.
    pub client_id: Option<String>,
    #[serde(serialize_with = "redacted")]
    pub client_secret: Option<SecretString>,
    pub client_secret_file: Option<PathBuf>,
    /// Upper bound for one check or lookup call; past it the request answers 503.
    pub request_timeout_ms: u64,
    /// Upper bound for delivering a relationship batch on the request path (design D-2.4).
    pub write_timeout_ms: u64,
}

impl Default for PylorosAuthzConfig {
    fn default() -> Self {
        Self {
            url: None,
            client_id: None,
            client_secret: None,
            client_secret_file: None,
            request_timeout_ms: 1000,
            write_timeout_ms: 2000,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct LinksConfig {
    /// Origin of the web app that serves `/s/{token}`, used to build link URLs; without it
    /// link URLs are relative (`/s/{token}`).
    pub public_base_url: Option<String>,
    /// Longest lifetime a link may be given, and the lifetime of links created without an
    /// expiry; 0 allows links that never expire. At most [`MAX_LINK_EXPIRY_DAYS`].
    pub max_expiry_days: u64,
    /// Wrong passwords allowed per link and client (an IPv4 address or an IPv6 /64) per minute
    /// (at least 1), then 429.
    pub password_attempts_per_minute: u32,
    /// Wrong passwords allowed per link from every client together per minute (at least 1),
    /// then 429.
    pub link_password_attempts_per_minute: u32,
    /// Opens of unknown or gone tokens allowed per client per minute (at least 1), then 429.
    pub failed_opens_per_minute: u32,
    /// Argon2id runs (link password checks and hashes, about 19 MiB each) allowed at once in
    /// the process (at least 1); past it a request answers 503 with `Retry-After`.
    pub max_concurrent_password_checks: usize,
}

/// The longest `links.max_expiry_days` accepted (100 years).
pub const MAX_LINK_EXPIRY_DAYS: u64 = 36_500;

impl Default for LinksConfig {
    fn default() -> Self {
        Self {
            public_base_url: None,
            max_expiry_days: 0,
            password_attempts_per_minute: 10,
            link_password_attempts_per_minute: 100,
            failed_opens_per_minute: 30,
            max_concurrent_password_checks: 8,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct FileRequestsConfig {
    /// Origin of the web app that serves `/r/{token}`; request URLs are relative without it.
    pub public_base_url: Option<String>,
    /// Largest file one upload may carry, whatever the request allows.
    pub max_file_bytes: u64,
    /// Uploads allowed per client address per minute, across requests, then 429.
    pub uploads_per_minute: u32,
    /// Uploads allowed into one request per minute, from every client, then 429.
    pub request_uploads_per_minute: u32,
}

impl Default for FileRequestsConfig {
    fn default() -> Self {
        Self {
            public_base_url: None,
            max_file_bytes: 1024 * 1024 * 1024,
            uploads_per_minute: 10,
            request_uploads_per_minute: 60,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct MetadataConfig {
    /// Largest metadata document in serialized bytes; 1 to 64 KiB (65536).
    pub max_doc_bytes: u64,
}

impl Default for MetadataConfig {
    fn default() -> Self {
        Self {
            max_doc_bytes: MAX_DOC_BYTES as u64,
        }
    }
}

/// The largest `search.batch_size` accepted: ten `check_bulk` calls of 100.
pub const MAX_SEARCH_BATCH_SIZE: u32 = 1_000;
/// The largest `search.max_batches` accepted.
pub const MAX_SEARCH_BATCHES: u32 = 20;
/// The largest `search.max_share_roots` accepted: the bound decision C8 promises.
pub const MAX_SEARCH_SHARE_ROOTS: u32 = 10_000;

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct SearchConfig {
    /// Candidates read per batch before their authorization check; 1 to 1000.
    pub batch_size: u32,
    /// Batches per search request before a partial page is returned; 1 to 20.
    pub max_batches: u32,
    /// Most share roots in a caller's search scope; 1 to 10000.
    pub max_share_roots: u32,
}

impl Default for SearchConfig {
    fn default() -> Self {
        let d = SearchSettings::default();
        Self {
            batch_size: d.batch_size,
            max_batches: d.max_batches,
            max_share_roots: d.max_share_roots,
        }
    }
}

/// What scans file-request uploads before they leave quarantine (decision B10).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum VirusScanBackend {
    /// `clamd` over TCP (`INSTREAM`).
    #[default]
    Clamav,
    /// Flags the EICAR test string only. Development and tests only.
    Fake,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct VirusScanConfig {
    pub backend: VirusScanBackend,
    /// `clamav`: `host:port` of clamd.
    pub clamd_addr: String,
    /// Deadline for each step of a scan (connecting, sending each chunk, the verdict after the
    /// last byte); a timeout retries the `virus_scan` job. Keep it above clamd's `MaxScanTime`.
    pub timeout_seconds: u64,
    /// `clamav`: largest content sent to clamd; larger files stay quarantined. At most clamd's
    /// `StreamMaxLength`, and at least `file_requests.max_file_bytes`.
    pub max_stream_bytes: u64,
    /// Accepts `backend = "fake"`, which releases everything but the EICAR test string from
    /// quarantine. Development and tests only.
    pub allow_fake: bool,
    /// Age at which an upload still quarantined (its scan job dead-lettered and not requeued)
    /// is deleted by the quarantine sweep.
    pub quarantine_max_age_hours: u64,
}

impl Default for VirusScanConfig {
    fn default() -> Self {
        Self {
            backend: VirusScanBackend::Clamav,
            clamd_addr: "127.0.0.1:3310".into(),
            timeout_seconds: 360,
            max_stream_bytes: 1024 * 1024 * 1024,
            allow_fake: false,
            quarantine_max_age_hours: 72,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ObservabilityConfig {
    /// Address of the Prometheus `/metrics` listener, served by every role (decision A10).
    pub metrics_addr: SocketAddr,
    /// OTLP/HTTP collector receiving traces (`http://otel-collector:4318`); unset, no traces
    /// are exported (phase 7, S13).
    pub otlp_endpoint: Option<String>,
    /// Share of new traces sampled, from 0 to 1; a trace started upstream keeps its decision.
    pub trace_sample_ratio: f64,
    /// `service.namespace` of exported traces; `service.name` is the role.
    pub service_namespace: String,
    /// Where errors and panics are reported (secret); unset, nothing is sent.
    #[serde(serialize_with = "redacted")]
    pub sentry_dsn: Option<SecretString>,
    pub sentry_dsn_file: Option<PathBuf>,
}

impl Default for ObservabilityConfig {
    fn default() -> Self {
        Self {
            metrics_addr: SocketAddr::from(([127, 0, 0, 1], 9464)),
            otlp_endpoint: None,
            trace_sample_ratio: 0.1,
            service_namespace: "rustdrive".into(),
            sentry_dsn: None,
            sentry_dsn_file: None,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ShutdownConfig {
    /// After a stop signal, keep serving while `/readyz` answers 503, so load balancers stop
    /// routing here before the listener closes.
    pub readiness_grace_seconds: u64,
    /// Then wait at most this long for in-flight requests.
    pub drain_seconds: u64,
}

impl Default for ShutdownConfig {
    fn default() -> Self {
        Self {
            readiness_grace_seconds: 5,
            drain_seconds: 30,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    #[default]
    Json,
    Pretty,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct LogConfig {
    pub format: LogFormat,
    /// `tracing` filter directive, e.g. `info` or `rustdrive=debug,info`.
    pub level: String,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            format: LogFormat::Json,
            level: "info".into(),
        }
    }
}

#[allow(clippy::ref_option, reason = "serde's serialize_with passes &T")]
fn redacted<S: Serializer>(value: &Option<SecretString>, s: S) -> Result<S::Ok, S::Error> {
    match value {
        Some(_) => s.serialize_str("[redacted]"),
        None => s.serialize_none(),
    }
}

/// Configuration errors. Messages name settings, never their values.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("invalid configuration: {0}")]
    Invalid(String),
    #[error(
        "{key} holds a secret and may not be set in the config file; use RUSTDRIVE_{env} or {key}_file"
    )]
    SecretInFile { key: String, env: String },
    #[error("cannot read {key}_file: {reason}")]
    SecretFile { key: String, reason: String },
    #[error("missing required settings for the selected roles: {}", .0.join(", "))]
    Missing(Vec<&'static str>),
}

impl Config {
    /// Loads defaults, then `file` (if given), then the environment.
    pub fn load(file: Option<&Path>) -> Result<Self, ConfigError> {
        // Only `RUSTDRIVE_<SECTION>__<KEY>` names are settings. Other `RUSTDRIVE_*` variables
        // (`RUSTDRIVE_CONFIG`, test fixtures) are not, and must not fail as unknown settings.
        let env = Env::prefixed("RUSTDRIVE_")
            .filter(|key| key.as_str().contains("__"))
            .split("__");
        let mut figment = Figment::new();
        if let Some(path) = file {
            let from_file = Figment::from(Toml::file_exact(path));
            let in_file = SECRET_KEYS
                .iter()
                .find(|key| from_file.contains(key))
                .map(|key| (*key).to_owned())
                .or_else(|| shards::shard_secret_in_file(&from_file));
            if let Some(key) = in_file {
                let env = key.replace('.', "__").to_uppercase();
                return Err(ConfigError::SecretInFile { key, env });
            }
            figment = figment.merge(Toml::file_exact(path));
        }
        let mut config: Self = figment
            .merge(env)
            .extract()
            .map_err(|e| ConfigError::Invalid(describe(&e)))?;
        config.resolve_secret_files()?;
        config.resolve_phase7_secret_files()?;
        config.database.resolve_shard_secret_files()?;
        Ok(config)
    }

    /// Fills each secret from its `*_file` setting when the environment did not set it.
    fn resolve_secret_files(&mut self) -> Result<(), ConfigError> {
        let db = &mut self.database;
        fill_secret("database.url", &mut db.url, db.url_file.as_deref())?;
        let file = db.audit_url_file.as_deref();
        fill_secret("database.audit_url", &mut db.audit_url, file)?;
        let blob = &mut self.blob;
        let file = blob.secret_access_key_file.as_deref();
        fill_secret("blob.secret_access_key", &mut blob.secret_access_key, file)?;
        let api = &mut self.api;
        let file = api.signing_key_file.as_deref();
        fill_secret("api.signing_key", &mut api.signing_key, file)?;
        let id = &mut self.identity;
        let file = id.introspection_client_secret_file.as_deref();
        let key = "identity.introspection_client_secret";
        fill_secret(key, &mut id.introspection_client_secret, file)?;
        let kms = &mut self.kms;
        let file = kms.vault_token_file.as_deref();
        fill_secret("kms.vault_token", &mut kms.vault_token, file)?;
        let pyloros = &mut self.authz.pyloros;
        let file = pyloros.client_secret_file.as_deref();
        let key = "authz.pyloros.client_secret";
        fill_secret(key, &mut pyloros.client_secret, file)?;
        let hooks = &mut self.hooks;
        let file = hooks.token_file.as_deref();
        fill_secret("hooks.token", &mut hooks.token, file)?;
        let ipfs = &mut self.ipfs;
        let file = ipfs.cluster_token_file.as_deref();
        fill_secret("ipfs.cluster_token", &mut ipfs.cluster_token, file)?;
        let ai = &mut self.ai;
        fill_secret("ai.api_key", &mut ai.api_key, ai.api_key_file.as_deref())
    }

    /// The use-case settings derived from this configuration.
    pub fn app_settings(&self) -> Settings {
        const HOUR: u64 = 60 * 60;
        const DAY: u64 = 24 * HOUR;
        Settings {
            max_depth: DepthLimit::new(self.drive.max_depth),
            trash_retention: Duration::from_secs(self.drive.trash_retention_days * DAY),
            delete_part_nodes: Settings::DELETE_PART_NODES,
            simple_upload_max_bytes: self.upload.simple_max_bytes,
            upload_max_bytes: self.upload.max_bytes,
            upload_expiry: Duration::from_secs(self.upload.expiry_hours * HOUR),
            event_retention: Duration::from_secs(self.changes.retention_days * DAY),
            idempotency_ttl: Duration::from_secs(self.api.idempotency_ttl_hours * HOUR),
            audit_verify: self.audit_verify_policy(),
            links: self.link_settings(),
            file_requests: self.file_request_settings(),
            metadata: self.metadata_settings(),
            search: self.search_settings(),
            hooks: self.hooks.settings(),
            webhooks: self.webhooks.settings(),
            sites: self.sites.settings(self.arweave.price_margin_percent),
            quotas: self.quotas.settings(),
            retention: self.retention.settings(),
            thumbnails: self.thumbnails.settings(),
            ai: self.ai.settings(),
        }
    }

    /// The metadata document cap: between 1 byte and the 64 KiB the API promises.
    pub fn metadata_settings(&self) -> MetadataSettings {
        let max = usize::try_from(self.metadata.max_doc_bytes).unwrap_or(MAX_DOC_BYTES);
        MetadataSettings {
            max_doc_bytes: max.clamp(1, MAX_DOC_BYTES),
        }
    }

    /// The search batch sizes and caps; each at least 1.
    pub fn search_settings(&self) -> SearchSettings {
        let c = &self.search;
        SearchSettings {
            batch_size: c.batch_size.max(1),
            max_batches: c.max_batches.max(1),
            max_share_roots: c.max_share_roots.max(1),
        }
    }

    /// The share-link settings (`links`).
    pub fn link_settings(&self) -> LinkSettings {
        const DAY: u64 = 24 * 60 * 60;
        let links = &self.links;
        let days = links.max_expiry_days.min(MAX_LINK_EXPIRY_DAYS);
        LinkSettings {
            public_base_url: links.public_base_url.clone(),
            max_expiry: (days > 0).then(|| Duration::from_secs(days * DAY)),
            password_attempts: Rate::per_minute(links.password_attempts_per_minute.max(1)),
            link_password_attempts: Rate::per_minute(
                links.link_password_attempts_per_minute.max(1),
            ),
            failed_opens: Rate::per_minute(links.failed_opens_per_minute.max(1)),
            password_checks: PasswordChecks::new(links.max_concurrent_password_checks),
        }
    }

    /// The file-request use cases' caps and rate limits.
    pub fn file_request_settings(&self) -> FileRequestSettings {
        let c = &self.file_requests;
        FileRequestSettings {
            public_base_url: c.public_base_url.clone(),
            max_file_bytes: c.max_file_bytes,
            uploads_per_minute: c.uploads_per_minute,
            request_uploads_per_minute: c.request_uploads_per_minute,
        }
    }

    /// The audit writer's checkpoint policy.
    pub fn checkpoint_policy(&self) -> CheckpointPolicy {
        CheckpointPolicy {
            every_entries: self.audit.checkpoint_every_entries,
            every: Duration::from_secs(self.audit.checkpoint_every_seconds),
        }
    }

    /// What audit verification requires: the writer's checkpoint coverage, and checkpoints
    /// signed by `kms.signing_key_id` or a retired signing key.
    pub fn audit_verify_policy(&self) -> VerifyPolicy {
        let current = std::iter::once(self.kms.signing_key_id.clone());
        let retired = self.audit.retired_signing_key_ids.iter().cloned();
        VerifyPolicy::for_writer(
            self.checkpoint_policy(),
            DEFAULT_BATCH,
            current.chain(retired),
        )
    }

    /// `api.cors_allowed_origins`, validated; an invalid origin stops startup.
    pub fn cors_origins(&self) -> anyhow::Result<Vec<rustdrive_http::cors::Origin>> {
        self.api
            .cors_allowed_origins
            .iter()
            .map(|origin| rustdrive_http::cors::parse_origin(origin).map_err(anyhow::Error::msg))
            .collect()
    }

    /// `api.trusted_proxies`, validated; an invalid entry stops startup.
    pub fn trusted_proxies(&self) -> anyhow::Result<Vec<rustdrive_http::client_ip::IpNet>> {
        self.api
            .trusted_proxies
            .iter()
            .map(|entry| rustdrive_http::client_ip::parse_proxy(entry).map_err(anyhow::Error::msg))
            .collect()
    }

    /// Checks that every setting the selected roles need is present.
    pub fn validate_for(&self, roles: &RoleSet) -> Result<(), ConfigError> {
        let mut missing = Vec::new();
        // The s3, dav and mcp roles run the same use cases as the api role.
        let needs_db = [Role::Api, Role::Worker, Role::S3, Role::Dav, Role::Mcp]
            .into_iter()
            .any(|role| roles.contains(role));
        // The sites role decrypts published snapshots: the database and blob storage, no
        // identity or authorization service (phase 6 C16).
        let needs_storage = needs_db || roles.contains(Role::Sites);
        if needs_storage && !self.database.is_configured() {
            missing.push("database.url");
        }
        // The worker needs blob storage too: the upload expiry task deletes staged objects.
        if needs_storage {
            if self.blob.endpoint.is_none() {
                missing.push("blob.endpoint");
            }
            if self.blob.access_key_id.is_none() {
                missing.push("blob.access_key_id");
            }
            if self.blob.secret_access_key.is_none() {
                missing.push("blob.secret_access_key");
            }
        }
        let verifies_tokens = roles.contains(Role::Api) || roles.contains(Role::Mcp);
        if verifies_tokens && self.identity.issuer.is_none() {
            missing.push("identity.issuer");
        }
        if roles.contains(Role::Mcp) && self.mcp.resource_url.is_none() {
            missing.push("mcp.resource_url");
        }
        if needs_db {
            missing.extend(self.missing_authz_settings());
        }
        missing.extend(self.missing_hook_settings(roles));
        missing.extend(self.missing_publishing_settings(roles));
        missing.extend(self.ai.missing(needs_db, roles.contains(Role::Worker)));
        if !missing.is_empty() {
            return Err(ConfigError::Missing(missing));
        }
        if needs_db {
            self.ensure_safe_backends()?;
        }
        self.hooks.ensure_token_strong()?;
        self.ensure_limits_in_range()?;
        self.ensure_protocol_limits_in_range()?;
        self.ensure_publishing_settings()?;
        self.ensure_phase7_settings()?;
        self.ensure_phase8_settings()?;
        self.ensure_phase9_settings()?;
        self.operator.ensure_valid()?;
        self.ensure_quota_settings()?;
        self.ensure_retention_settings()?;
        self.ensure_thumbnail_settings()?;
        self.ensure_ai_settings()?;
        self.ensure_resource_settings(roles)
    }

    /// `quotas.*` and `usage.*` (Q20): the plan table, the fallback plan, the level policy and
    /// the bounds.
    pub(crate) fn ensure_quota_settings(&self) -> Result<(), ConfigError> {
        self.quotas.ensure_valid()?;
        let limits = self.quotas.limits().into_iter().chain(self.usage.limits());
        for (key, value, min, max) in limits {
            if !(min..=max).contains(&value) {
                return Err(ConfigError::Invalid(format!(
                    "{key} must be between {min} and {max}, not {value}"
                )));
            }
        }
        Ok(())
    }

    /// Phase 6 (C26): workers need the IPFS endpoints of their mode and the Arweave wallet,
    /// API nodes the wallet's address, the sites role `sites.domain`.
    fn missing_publishing_settings(&self, roles: &RoleSet) -> Vec<&'static str> {
        let (api, worker) = (roles.contains(Role::Api), roles.contains(Role::Worker));
        let mut missing = self.ipfs.missing(worker);
        missing.extend(self.arweave.missing(api, worker));
        missing.extend(self.sites.missing(roles.contains(Role::Sites)));
        missing
    }

    /// The phase-6 URLs, domain and bounds.
    fn ensure_publishing_settings(&self) -> Result<(), ConfigError> {
        if let Some(key) = self
            .ipfs
            .invalid_url()
            .or_else(|| self.arweave.invalid_url())
        {
            return Err(ConfigError::Invalid(format!(
                "{key} must be an http:// or https:// URL"
            )));
        }
        self.sites.ensure_valid()?;
        let limits = self
            .ipfs
            .limits()
            .into_iter()
            .chain(self.arweave.limits())
            .chain(self.sites.limits())
            .chain(self.publishing.limits());
        for (key, value, min, max) in limits {
            if !(min..=max).contains(&value) {
                return Err(ConfigError::Invalid(format!(
                    "{key} must be between {min} and {max}, not {value}"
                )));
            }
        }
        Ok(())
    }

    /// The `hooks` role needs only `hooks.token` (no database, blob store, KMS or identity);
    /// a caller that names `hooks.endpoint` needs the same token. A blank token is missing.
    fn missing_hook_settings(&self, roles: &RoleSet) -> Option<&'static str> {
        let calls_hooks = self.hooks.endpoint.is_some()
            && [Role::Api, Role::Worker, Role::S3, Role::Dav, Role::Mcp]
                .into_iter()
                .any(|role| roles.contains(role));
        let needs_token = roles.contains(Role::Hooks) || calls_hooks;
        (needs_token && !self.hooks.has_token()).then_some("hooks.token")
    }

    /// Checks the public URLs published in protected-resource documents and the `/mcp`
    /// token audience.
    fn ensure_resource_settings(&self, roles: &RoleSet) -> Result<(), ConfigError> {
        if let Some(url) = &self.identity.resource_url
            && !mcp::is_http_url(url)
        {
            return Err(ConfigError::Invalid(
                "identity.resource_url must be an http:// or https:// URL".into(),
            ));
        }
        if roles.contains(Role::Mcp) {
            self.mcp.ensure_own_audience(&self.identity.audience)?;
        }
        self.mcp.ensure_valid()
    }

    /// The phase-4a limits, as [`Self::ensure_limits_in_range`] checks the others.
    fn ensure_protocol_limits_in_range(&self) -> Result<(), ConfigError> {
        let limits = [
            (
                "s3.multipart_expiry_hours",
                self.s3.multipart_expiry_hours,
                1,
                s3::MAX_MULTIPART_EXPIRY_HOURS,
            ),
            (
                "dav.max_lock_seconds",
                self.dav.max_lock_seconds,
                1,
                dav::MAX_LOCK_SECONDS,
            ),
            (
                "dav.safe_save_window_seconds",
                self.dav.safe_save_window_seconds,
                0,
                dav::MAX_SAFE_SAVE_WINDOW_SECONDS,
            ),
            (
                "access_keys.cache_seconds",
                self.access_keys.cache_seconds,
                0,
                access_keys::MAX_CACHE_SECONDS,
            ),
            (
                "access_keys.failed_auth_per_window",
                self.access_keys.failed_auth_per_window.into(),
                1,
                u32::MAX.into(),
            ),
            (
                "access_keys.failed_auth_window_seconds",
                self.access_keys.failed_auth_window_seconds,
                1,
                24 * 60 * 60,
            ),
        ];
        let phase5 = self
            .hooks
            .limits()
            .into_iter()
            .chain(self.webhooks.limits())
            .chain(self.egress.limits())
            .chain(self.watch_limits());
        for (key, value, min, max) in limits.into_iter().chain(phase5) {
            if !(min..=max).contains(&value) {
                return Err(ConfigError::Invalid(format!(
                    "{key} must be between {min} and {max}, not {value}"
                )));
            }
        }
        self.s3.ensure_valid_region().map_err(ConfigError::Invalid)
    }

    /// The `changes.watch_*` bounds, as `(key, value, min, max)`.
    fn watch_limits(&self) -> [(&'static str, u64, u64, u64); 3] {
        let c = &self.changes;
        [
            (
                "changes.watch_keepalive_seconds",
                c.watch_keepalive_seconds,
                1,
                300,
            ),
            (
                "changes.watch_max_streams_per_principal",
                c.watch_max_streams_per_principal.into(),
                1,
                1000,
            ),
            ("changes.watch_max_seconds", c.watch_max_seconds, 10, 86_400),
        ]
    }

    /// The numeric limits whose out-of-range value would silently change what the API
    /// promises, as `(key, value, min, max)`.
    fn bounded_limits(&self) -> [(&'static str, u64, u64, u64); 5] {
        let search = &self.search;
        [
            (
                "links.max_expiry_days",
                self.links.max_expiry_days,
                0,
                MAX_LINK_EXPIRY_DAYS,
            ),
            (
                "metadata.max_doc_bytes",
                self.metadata.max_doc_bytes,
                1,
                MAX_DOC_BYTES as u64,
            ),
            (
                "search.batch_size",
                search.batch_size.into(),
                1,
                MAX_SEARCH_BATCH_SIZE.into(),
            ),
            (
                "search.max_batches",
                search.max_batches.into(),
                1,
                MAX_SEARCH_BATCHES.into(),
            ),
            (
                "search.max_share_roots",
                search.max_share_roots.into(),
                1,
                MAX_SEARCH_SHARE_ROOTS.into(),
            ),
        ]
    }

    /// Refuses a limit outside its range instead of clamping it silently.
    fn ensure_limits_in_range(&self) -> Result<(), ConfigError> {
        for (key, value, min, max) in self.bounded_limits() {
            if !(min..=max).contains(&value) {
                return Err(ConfigError::Invalid(format!(
                    "{key} must be between {min} and {max}, not {value}"
                )));
            }
        }
        Ok(())
    }

    /// Refuses backends that would silently weaken security: the fake virus scanner unless
    /// `virus_scan.allow_fake` is set. Also refuses a clamd stream limit below the
    /// file-request size limit, which would keep the larger uploads quarantined for good.
    fn ensure_safe_backends(&self) -> Result<(), ConfigError> {
        let scan = &self.virus_scan;
        if scan.backend == VirusScanBackend::Fake && !scan.allow_fake {
            return Err(ConfigError::Invalid(
                "virus_scan.backend = \"fake\" detects only the EICAR test string; \
                 set virus_scan.allow_fake for development or tests"
                    .into(),
            ));
        }
        if scan.backend == VirusScanBackend::Clamav
            && scan.max_stream_bytes < self.file_requests.max_file_bytes
        {
            return Err(ConfigError::Invalid(
                "virus_scan.max_stream_bytes is below file_requests.max_file_bytes, \
                 so larger uploads could never be scanned"
                    .into(),
            ));
        }
        if scan.quarantine_max_age_hours == 0 {
            return Err(ConfigError::Invalid(
                "virus_scan.quarantine_max_age_hours must be at least 1, \
                 or uploads would be deleted before their scan"
                    .into(),
            ));
        }
        Ok(())
    }

    /// The database this node connects to: `database.url`, or in the shard form the first
    /// shard's (`DatabaseConfig::first_shard`) until per-shard runtimes serve every shard.
    pub fn database_url(&self) -> Option<&str> {
        let first = self
            .database
            .first_shard()
            .and_then(|(_, s)| s.url.as_ref());
        self.database
            .url
            .as_ref()
            .or(first)
            .map(ExposeSecret::expose_secret)
    }

    /// Phase 8: one database form, valid shards, the move bounds and `worker.shards`.
    fn ensure_phase8_settings(&self) -> Result<(), ConfigError> {
        self.database.ensure_valid_shards()?;
        for (key, value, min, max) in self.moves.limits() {
            if !(min..=max).contains(&value) {
                return Err(ConfigError::Invalid(format!(
                    "{key} must be between {min} and {max}, not {value}"
                )));
            }
        }
        let served = self.database.shard_connections()?;
        let unknown = self.worker.shards.iter().find(|id| {
            !rustdrive_domain::shard::ShardId::parse(id).is_ok_and(|id| served.contains_key(&id))
        });
        match unknown {
            Some(id) => Err(ConfigError::Invalid(format!(
                "worker.shards names {id:?}, which is not a configured shard"
            ))),
            None => Ok(()),
        }
    }

    /// Phase 9 (L12, L22): `move.online.*` bounds and each shard's replication transport.
    fn ensure_phase9_settings(&self) -> Result<(), ConfigError> {
        let online = &self.moves.online;
        online.ensure_valid()?;
        for (id, shard) in &self.database.shards {
            if shard.ensure_secure_replication(id, online.allow_insecure_transport)? {
                tracing::warn!(
                    shard = %id,
                    "move.online.allow_insecure_transport is set: the shard's replication \
                     connection does not verify the server (test environments only)"
                );
            }
        }
        Ok(())
    }

    /// The `authz.pyloros` settings a Pyloros backend needs, when they are absent.
    fn missing_authz_settings(&self) -> Vec<&'static str> {
        if self.authz.backend != AuthzBackend::Pyloros {
            return Vec::new();
        }
        let p = &self.authz.pyloros;
        [
            ("authz.pyloros.url", p.url.is_none()),
            ("authz.pyloros.client_id", p.client_id.is_none()),
            ("authz.pyloros.client_secret", p.client_secret.is_none()),
        ]
        .into_iter()
        .filter_map(|(key, absent)| absent.then_some(key))
        .collect()
    }

    /// Phase 7: fills `database.replica_url` and `observability.sentry_dsn` from their files.
    fn resolve_phase7_secret_files(&mut self) -> Result<(), ConfigError> {
        let db = &mut self.database;
        let file = db.replica_url_file.as_deref();
        fill_secret("database.replica_url", &mut db.replica_url, file)?;
        let obs = &mut self.observability;
        let file = obs.sentry_dsn_file.as_deref();
        fill_secret("observability.sentry_dsn", &mut obs.sentry_dsn, file)
    }

    /// Phase 7: the GC, replica, lock-pool and telemetry settings.
    fn ensure_phase7_settings(&self) -> Result<(), ConfigError> {
        let limits = self
            .gc
            .limits()
            .into_iter()
            .chain(self.database.scale_limits());
        for (key, value, min, max) in limits {
            if !(min..=max).contains(&value) {
                return Err(ConfigError::Invalid(format!(
                    "{key} must be between {min} and {max}, not {value}"
                )));
            }
        }
        self.gc.ensure_safe()?;
        self.database.ensure_valid_replica()?;
        self.observability.ensure_valid()
    }
}

fn fill_secret(
    key: &str,
    value: &mut Option<SecretString>,
    file: Option<&Path>,
) -> Result<(), ConfigError> {
    if value.is_none()
        && let Some(path) = file
    {
        *value = Some(read_secret(key, path)?);
    }
    Ok(())
}

fn read_secret(key: &str, path: &Path) -> Result<SecretString, ConfigError> {
    std::fs::read_to_string(path)
        .map(|s| SecretString::from(s.trim_end_matches(['\n', '\r']).to_owned()))
        .map_err(|e| ConfigError::SecretFile {
            key: key.to_owned(),
            reason: e.kind().to_string(),
        })
}

/// Figment errors can quote values; keep only the path and kind.
fn describe(err: &figment::Error) -> String {
    let path = err.path.join(".");
    let kind = match &err.kind {
        // `actual` quotes the value, which may be a misplaced secret: name only the expected type.
        figment::error::Kind::InvalidType(_, expected)
        | figment::error::Kind::InvalidValue(_, expected) => format!("expected {expected}"),
        figment::error::Kind::UnknownField(field, _) => format!("unknown setting `{field}`"),
        other => other.to_string(),
    };
    if path.is_empty() {
        kind
    } else {
        format!("{path}: {kind}")
    }
}

/// Every setting key, dotted, as documented in `docs/operations.md`.
#[cfg(test)]
fn documented_keys() -> Vec<String> {
    let value = serde_json::to_value(Config::default()).unwrap_or_default();
    let mut keys = Vec::new();
    flatten("", &value, &mut keys);
    keys
}

#[cfg(test)]
fn flatten(prefix: &str, value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                let key = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                flatten(&key, v, out);
            }
        }
        _ => out.push(prefix.to_owned()),
    }
}

#[cfg(test)]
#[allow(clippy::result_large_err, reason = "figment::Jail's closure signature")]
mod tests {
    use super::*;

    #[test]
    fn cors_origins_are_validated() {
        let mut config = Config::default();
        assert_eq!(
            config.cors_origins().unwrap(),
            Vec::<rustdrive_http::cors::Origin>::new()
        );
        config.api.cors_allowed_origins = vec!["http://127.0.0.1:28080".into()];
        assert_eq!(config.cors_origins().unwrap().len(), 1);
        config
            .api
            .cors_allowed_origins
            .push("https://app.example.com/".into());
        let err = config.cors_origins().unwrap_err().to_string();
        assert!(err.contains("https://app.example.com/"), "{err}");
    }

    #[test]
    fn metadata_and_search_settings_are_bounded() {
        let mut config = Config::default();
        assert_eq!(config.metadata_settings().max_doc_bytes, MAX_DOC_BYTES);
        assert_eq!(config.search_settings(), SearchSettings::default());
        config.metadata.max_doc_bytes = 1 << 20;
        config.search.batch_size = 0;
        assert_eq!(config.metadata_settings().max_doc_bytes, MAX_DOC_BYTES);
        assert_eq!(config.search_settings().batch_size, 1);
        config.metadata.max_doc_bytes = 1024;
        assert_eq!(config.app_settings().metadata.max_doc_bytes, 1024);
    }

    #[test]
    fn trusted_proxies_are_validated() {
        let mut config = Config::default();
        assert_eq!(config.trusted_proxies().unwrap(), []);
        config.api.trusted_proxies = vec!["10.0.0.0/8".into(), "192.0.2.7".into()];
        assert_eq!(config.trusted_proxies().unwrap().len(), 2);
        config.api.trusted_proxies.push("proxy.internal".into());
        let err = config.trusted_proxies().unwrap_err().to_string();
        assert!(err.contains("proxy.internal"), "{err}");
    }
    use figment::Jail;

    /// Runs `f` with an isolated environment and working directory.
    fn jailed(f: impl FnOnce(&mut Jail) -> figment::error::Result<()>) {
        Jail::expect_with(f);
    }

    #[test]
    fn cors_origins_come_from_the_documented_env_form() {
        jailed(|jail| {
            jail.set_env(
                "RUSTDRIVE_API__CORS_ALLOWED_ORIGINS",
                r#"["http://127.0.0.1:28080", "http://127.0.0.1:5173"]"#,
            );
            let c = Config::load(None).unwrap();
            assert_eq!(
                c.api.cors_allowed_origins,
                ["http://127.0.0.1:28080", "http://127.0.0.1:5173"]
            );
            Ok(())
        });
    }

    #[test]
    fn defaults_apply_without_file_or_env() {
        jailed(|_| {
            let c = Config::load(None).unwrap();
            assert_eq!(c.api.listen.port(), 8080);
            assert_eq!(c.shutdown.drain_seconds, 30);
            Ok(())
        });
    }

    #[test]
    fn job_kind_limits_are_read_by_kind_name() {
        jailed(|jail| {
            jail.create_file(
                "rd.toml",
                "[jobs.kinds.\"trash.purge\"]\nmax_running = 2\nmax_attempts = 3\n",
            )?;
            let c = Config::load(Some(Path::new("rd.toml"))).unwrap();
            let purge = &c.jobs.kinds["trash.purge"];
            assert_eq!((purge.max_running, purge.max_attempts), (Some(2), Some(3)));
            Ok(())
        });
    }

    /// The dot of `ai.process` separates settings in a variable's name, so such a kind is set as a
    /// table in the value (docs/ops/coolify.md), next to kinds that have a variable of their own.
    #[test]
    fn a_job_kind_with_a_dot_is_set_in_the_environment() {
        jailed(|jail| {
            jail.set_env("RUSTDRIVE_JOBS__KINDS", r#"{"ai.process"={max_running=2}}"#);
            jail.set_env("RUSTDRIVE_JOBS__KINDS__THUMBNAIL__MAX_RUNNING", "1");
            let c = Config::load(None).unwrap();
            assert_eq!(c.jobs.kinds["ai.process"].max_running, Some(2));
            assert_eq!(c.jobs.kinds["thumbnail"].max_running, Some(1));
            Ok(())
        });
    }

    #[test]
    fn environment_overrides_file() {
        jailed(|jail| {
            jail.create_file("rd.toml", "[api]\nlisten = \"127.0.0.1:8080\"\n")?;
            let c = Config::load(Some(Path::new("rd.toml"))).unwrap();
            assert_eq!(c.api.listen.port(), 8080);
            jail.set_env("RUSTDRIVE_API__LISTEN", "127.0.0.1:9090");
            let c = Config::load(Some(Path::new("rd.toml"))).unwrap();
            assert_eq!(c.api.listen.port(), 9090);
            Ok(())
        });
    }

    // Regression: RUSTDRIVE_CONFIG (the CLI's own flag) and other non-setting RUSTDRIVE_*
    // variables were parsed as unknown settings and stopped the process.
    #[test]
    fn non_setting_variables_are_ignored() {
        jailed(|jail| {
            jail.set_env("RUSTDRIVE_CONFIG", "/etc/rustdrive.toml");
            jail.set_env("RUSTDRIVE_TEST_DATABASE_URL", "postgres://x");
            let c = Config::load(None).unwrap();
            assert_eq!(c.api.listen.port(), 8080);
            jail.set_env("RUSTDRIVE_APII__LISTEN", "127.0.0.1:1");
            let err = Config::load(None).unwrap_err().to_string();
            assert!(
                err.contains("apii"),
                "typo in a section name must still fail: {err}"
            );
            Ok(())
        });
    }

    #[test]
    fn secret_from_environment_is_accepted() {
        jailed(|jail| {
            jail.set_env("RUSTDRIVE_DATABASE__URL", "postgres://u:p@h/db");
            let c = Config::load(None).unwrap();
            assert_eq!(c.database_url(), Some("postgres://u:p@h/db"));
            Ok(())
        });
    }

    #[test]
    fn secret_in_file_is_rejected_without_printing_it() {
        jailed(|jail| {
            jail.create_file(
                "rd.toml",
                "[database]\nurl = \"postgres://u:hunter2@h/db\"\n",
            )?;
            let err = Config::load(Some(Path::new("rd.toml")))
                .unwrap_err()
                .to_string();
            assert!(err.contains("database.url"), "{err}");
            assert!(err.contains("RUSTDRIVE_DATABASE__URL"), "{err}");
            assert!(!err.contains("hunter2"), "{err}");
            Ok(())
        });
    }

    #[test]
    fn secret_file_is_read_and_trimmed() {
        jailed(|jail| {
            jail.create_file("db-url", "postgres://u:p@h/db\n")?;
            jail.create_file("rd.toml", "[database]\nurl_file = \"db-url\"\n")?;
            let c = Config::load(Some(Path::new("rd.toml"))).unwrap();
            assert_eq!(c.database_url(), Some("postgres://u:p@h/db"));
            Ok(())
        });
    }

    #[test]
    fn unknown_setting_is_rejected() {
        jailed(|jail| {
            jail.create_file("rd.toml", "[api]\nlistne = \"127.0.0.1:1\"\n")?;
            let err = Config::load(Some(Path::new("rd.toml")))
                .unwrap_err()
                .to_string();
            assert!(err.contains("listne"), "{err}");
            Ok(())
        });
    }

    #[test]
    fn invalid_value_error_does_not_echo_it() {
        jailed(|jail| {
            jail.set_env("RUSTDRIVE_DATABASE__MAX_CONNECTIONS", "not-a-number-s3cr3t");
            let err = Config::load(None).unwrap_err().to_string();
            assert!(err.contains("database.max_connections"), "{err}");
            assert!(!err.contains("s3cr3t"), "{err}");
            Ok(())
        });
    }

    #[test]
    fn missing_settings_are_named() {
        let c = Config::default();
        let roles: RoleSet = "api,worker".parse().unwrap();
        let err = c.validate_for(&roles).unwrap_err().to_string();
        for key in ["database.url", "blob.endpoint", "identity.issuer"] {
            assert!(err.contains(key), "{err}");
        }
        let worker_only: RoleSet = "worker".parse().unwrap();
        let err = c.validate_for(&worker_only).unwrap_err().to_string();
        assert!(
            err.contains("database.url")
                && err.contains("blob.endpoint")
                && !err.contains("identity.issuer"),
            "{err}"
        );
    }

    #[test]
    fn the_mcp_role_needs_the_database_the_issuer_and_its_resource_url() {
        let c = Config::default();
        let mcp: RoleSet = "mcp".parse().unwrap();
        let err = c.validate_for(&mcp).unwrap_err().to_string();
        for key in [
            "database.url",
            "blob.endpoint",
            "identity.issuer",
            "mcp.resource_url",
        ] {
            assert!(err.contains(key), "{err}");
        }
        let both: RoleSet = "api,mcp".parse().unwrap();
        let err = c.validate_for(&both).unwrap_err().to_string();
        assert_eq!(err.matches("identity.issuer").count(), 1, "{err}");
    }

    fn ready_for_mcp() -> Config {
        let mut c = Config::default();
        c.database.url = Some(SecretString::from("postgres://h/db".to_owned()));
        c.blob.endpoint = Some("https://s3".into());
        c.blob.access_key_id = Some("k".into());
        c.blob.secret_access_key = Some(SecretString::from("s".to_owned()));
        c.identity.issuer = Some("https://id".into());
        c.mcp.resource_url = Some("https://d.example/mcp".into());
        c
    }

    /// An `mcp.audience` equal to the api's (or empty) would let `/mcp` accept REST tokens.
    #[test]
    fn the_mcp_role_refuses_the_api_audience_or_an_empty_one() {
        let mcp: RoleSet = "mcp".parse().unwrap();
        let mut c = ready_for_mcp();
        c.validate_for(&mcp).unwrap();
        for audience in [c.identity.audience.clone(), String::new()] {
            c.mcp.audience = audience;
            let err = c.validate_for(&mcp).unwrap_err().to_string();
            assert!(err.contains("mcp.audience"), "{err}");
            assert!(err.contains("identity.audience"), "{err}");
        }
        // Only the mcp role uses the setting.
        c.validate_for(&"api".parse().unwrap()).unwrap();
    }

    /// A path other than `/mcp` would make a 401 name a document the role does not serve.
    #[test]
    fn the_mcp_resource_url_must_name_the_served_path() {
        let mcp: RoleSet = "mcp".parse().unwrap();
        let mut c = ready_for_mcp();
        for url in ["https://d.example", "https://d.example/agents/mcp"] {
            c.mcp.resource_url = Some(url.into());
            let err = c.validate_for(&mcp).unwrap_err().to_string();
            assert!(err.contains("mcp.resource_url"), "{err}");
        }
    }

    #[test]
    fn the_api_resource_url_must_be_http() {
        let api: RoleSet = "api".parse().unwrap();
        let mut c = ready_for_mcp();
        c.identity.resource_url = Some("https://d.example".into());
        c.validate_for(&api).unwrap();
        c.identity.resource_url = Some("drive.example.com".into());
        let err = c.validate_for(&api).unwrap_err().to_string();
        assert!(err.contains("identity.resource_url"), "{err}");
    }

    #[test]
    fn mcp_settings_come_from_the_environment() {
        jailed(|jail| {
            jail.set_env("RUSTDRIVE_MCP__RESOURCE_URL", "https://d.example/mcp");
            jail.set_env("RUSTDRIVE_MCP__READ_CHUNK_BYTES", "1024");
            jail.set_env("RUSTDRIVE_IDENTITY__CLI_CLIENT_ID", "rustdrive-cli");
            let c = Config::load(None).unwrap();
            assert_eq!(c.mcp.resource_url.as_deref(), Some("https://d.example/mcp"));
            assert_eq!(c.mcp.read_chunk_bytes, 1024);
            assert_eq!(c.mcp.audience, "rustdrive-mcp");
            assert_eq!(c.identity.cli_client_id.as_deref(), Some("rustdrive-cli"));
            Ok(())
        });
    }

    #[test]
    fn debug_and_serialized_output_redact_secrets() {
        let mut c = Config::default();
        c.database.url = Some(SecretString::from("postgres://u:hunter2@h/db".to_owned()));
        c.blob.secret_access_key = Some(SecretString::from("s3-secret".to_owned()));
        let debug = format!("{c:?}");
        let json = serde_json::to_string(&c).unwrap();
        for text in [debug, json] {
            assert!(
                !text.contains("hunter2") && !text.contains("s3-secret"),
                "{text}"
            );
        }
    }

    #[test]
    fn phase_1_sections_have_defaults() {
        jailed(|_| {
            let c = Config::load(None).unwrap();
            assert_eq!(c.drive.max_depth, 14);
            assert_eq!(c.observability.metrics_addr.port(), 9464);
            assert!(c.observability.metrics_addr.ip().is_loopback());
            assert_eq!(c.kms.backend, KmsBackend::LocalFile);
            assert_eq!(c.identity.audience, "rustdrive");
            Ok(())
        });
    }

    #[test]
    fn app_settings_follow_the_configuration() {
        jailed(|jail| {
            jail.set_env("RUSTDRIVE_DRIVE__MAX_DEPTH", "5");
            jail.set_env("RUSTDRIVE_UPLOAD__EXPIRY_HOURS", "2");
            let s = Config::load(None).unwrap().app_settings();
            assert_eq!(s.max_depth.max(), 5);
            assert_eq!(s.upload_expiry, Duration::from_hours(2));
            Ok(())
        });
        let ours = Config::default().app_settings();
        let app = Settings::default();
        assert_eq!(ours.max_depth, app.max_depth);
        assert_eq!(ours.trash_retention, app.trash_retention);
        assert_eq!(ours.simple_upload_max_bytes, app.simple_upload_max_bytes);
        assert_eq!(ours.upload_max_bytes, app.upload_max_bytes);
        assert_eq!(ours.upload_expiry, app.upload_expiry);
        assert_eq!(ours.event_retention, app.event_retention);
        assert_eq!(ours.idempotency_ttl, app.idempotency_ttl);
        assert_eq!(ours.audit_verify, app.audit_verify);
        assert_eq!(ours.thumbnails, app.thumbnails);
        assert_eq!(ours.ai, app.ai);
    }

    #[test]
    fn audit_verification_trusts_the_current_and_retired_signing_keys() {
        jailed(|jail| {
            jail.set_env("RUSTDRIVE_KMS__SIGNING_KEY_ID", "audit-2027");
            jail.set_env("RUSTDRIVE_AUDIT__RETIRED_SIGNING_KEY_IDS", "[audit-2026]");
            jail.set_env("RUSTDRIVE_AUDIT__CHECKPOINT_EVERY_ENTRIES", "10");
            let policy = Config::load(None).unwrap().audit_verify_policy();
            let keys: Vec<_> = policy.signing_keys.iter().map(String::as_str).collect();
            assert_eq!(keys, ["audit-2026", "audit-2027"]);
            assert_eq!(policy.max_unsigned_entries, 10 + u64::from(DEFAULT_BATCH));
            Ok(())
        });
    }

    #[test]
    fn every_phase_1_secret_is_refused_in_the_file() {
        for (section, key) in [
            ("database", "audit_url"),
            ("api", "signing_key"),
            ("identity", "introspection_client_secret"),
            ("kms", "vault_token"),
        ] {
            jailed(|jail| {
                jail.create_file("rd.toml", &format!("[{section}]\n{key} = \"s3cr3t\"\n"))?;
                let err = Config::load(Some(Path::new("rd.toml")))
                    .unwrap_err()
                    .to_string();
                assert!(err.contains(&format!("{section}.{key}")), "{err}");
                assert!(!err.contains("s3cr3t"), "{err}");
                Ok(())
            });
        }
    }

    #[test]
    fn phase_2_sections_have_defaults() {
        jailed(|_| {
            let c = Config::load(None).unwrap();
            assert_eq!(c.authz.backend, AuthzBackend::Postgres);
            assert_eq!(c.authz.cache_ttl_seconds, 5);
            assert_eq!(c.authz.pyloros.write_timeout_ms, 2000);
            assert_eq!(c.links.password_attempts_per_minute, 10);
            assert_eq!(c.file_requests.max_file_bytes, 1 << 30);
            assert_eq!(c.virus_scan.backend, VirusScanBackend::Clamav);
            assert_eq!(c.virus_scan.clamd_addr, "127.0.0.1:3310");
            Ok(())
        });
    }

    #[test]
    fn phase_2_settings_come_from_the_environment() {
        jailed(|jail| {
            jail.set_env("RUSTDRIVE_AUTHZ__BACKEND", "pyloros");
            jail.set_env("RUSTDRIVE_AUTHZ__PYLOROS__URL", "http://pyloros:8080");
            jail.set_env("RUSTDRIVE_VIRUS_SCAN__BACKEND", "fake");
            jail.set_env("RUSTDRIVE_FILE_REQUESTS__UPLOADS_PER_MINUTE", "3");
            let c = Config::load(None).unwrap();
            assert_eq!(c.authz.backend, AuthzBackend::Pyloros);
            assert_eq!(c.authz.pyloros.url.as_deref(), Some("http://pyloros:8080"));
            assert_eq!(c.virus_scan.backend, VirusScanBackend::Fake);
            assert_eq!(c.file_requests.uploads_per_minute, 3);
            Ok(())
        });
    }

    #[test]
    fn the_pyloros_backend_needs_its_client() {
        let roles: RoleSet = "api".parse().unwrap();
        let mut c = Config::default();
        c.database.url = Some(SecretString::from("postgres://h/db".to_owned()));
        c.blob.endpoint = Some("https://s3".into());
        c.blob.access_key_id = Some("k".into());
        c.blob.secret_access_key = Some(SecretString::from("s".to_owned()));
        c.identity.issuer = Some("https://id".into());
        c.validate_for(&roles).unwrap();

        c.authz.backend = AuthzBackend::Pyloros;
        let err = c.validate_for(&roles).unwrap_err().to_string();
        for key in [
            "authz.pyloros.url",
            "authz.pyloros.client_id",
            "authz.pyloros.client_secret",
        ] {
            assert!(err.contains(key), "{err}");
        }
        c.authz.pyloros.url = Some("http://pyloros".into());
        c.authz.pyloros.client_id = Some("rustdrive".into());
        c.authz.pyloros.client_secret = Some(SecretString::from("s".to_owned()));
        c.validate_for(&roles).unwrap();
    }

    #[test]
    fn the_fake_virus_scanner_needs_an_explicit_opt_in() {
        let roles: RoleSet = "worker".parse().unwrap();
        let mut c = Config::default();
        c.database.url = Some(SecretString::from("postgres://h/db".to_owned()));
        c.blob.endpoint = Some("https://s3".into());
        c.blob.access_key_id = Some("k".into());
        c.blob.secret_access_key = Some(SecretString::from("s".to_owned()));
        c.validate_for(&roles).unwrap();
        c.virus_scan.backend = VirusScanBackend::Fake;
        let err = c.validate_for(&roles).unwrap_err().to_string();
        assert!(err.contains("virus_scan.allow_fake"), "{err}");
        c.virus_scan.allow_fake = true;
        c.validate_for(&roles).unwrap();
    }

    #[test]
    fn a_fake_scanner_set_from_the_environment_stops_every_role_without_the_opt_in() {
        jailed(|jail| {
            jail.set_env("RUSTDRIVE_DATABASE__URL", "postgres://h/db");
            jail.set_env("RUSTDRIVE_BLOB__ENDPOINT", "https://s3");
            jail.set_env("RUSTDRIVE_BLOB__ACCESS_KEY_ID", "k");
            jail.set_env("RUSTDRIVE_BLOB__SECRET_ACCESS_KEY", "s");
            jail.set_env("RUSTDRIVE_IDENTITY__ISSUER", "https://id");
            jail.set_env("RUSTDRIVE_VIRUS_SCAN__BACKEND", "fake");
            let c = Config::load(None).unwrap();
            for roles in ["api", "worker", "api,worker"] {
                let roles: RoleSet = roles.parse().unwrap();
                let err = c.validate_for(&roles).unwrap_err().to_string();
                assert!(err.contains("virus_scan.allow_fake"), "{err}");
            }
            jail.set_env("RUSTDRIVE_VIRUS_SCAN__ALLOW_FAKE", "true");
            let c = Config::load(None).unwrap();
            c.validate_for(&"api,worker".parse().unwrap()).unwrap();
            Ok(())
        });
    }

    #[test]
    fn link_lifetimes_are_bounded() {
        let roles: RoleSet = "worker".parse().unwrap();
        let mut c = Config::default();
        c.database.url = Some(SecretString::from("postgres://h/db".to_owned()));
        c.blob.endpoint = Some("https://s3".into());
        c.blob.access_key_id = Some("k".into());
        c.blob.secret_access_key = Some(SecretString::from("s".to_owned()));
        c.virus_scan.allow_fake = true;
        c.links.max_expiry_days = MAX_LINK_EXPIRY_DAYS;
        c.validate_for(&roles).unwrap();
        c.links.max_expiry_days = 10_000_000;
        let err = c.validate_for(&roles).unwrap_err().to_string();
        assert!(err.contains("links.max_expiry_days"), "{err}");
    }

    /// Metadata and search limits outside their range stop startup instead of being clamped:
    /// a document cap above the 64 KiB the API promises, more share roots than decision C8
    /// allows, or unbounded batches.
    #[test]
    fn metadata_and_search_limits_out_of_range_stop_startup() {
        type Change = fn(&mut Config);
        let roles: RoleSet = "api".parse().unwrap();
        let config = |change: Change| {
            let mut c = Config::default();
            c.identity.issuer = Some("https://id.example.com".into());
            c.database.url = Some(SecretString::from("postgres://h/db".to_owned()));
            c.blob.endpoint = Some("https://s3".into());
            c.blob.access_key_id = Some("k".into());
            c.blob.secret_access_key = Some(SecretString::from("s".to_owned()));
            c.virus_scan.allow_fake = true;
            change(&mut c);
            c.validate_for(&roles).err().map(|e| e.to_string())
        };
        assert_eq!(config(|_| {}), None);
        assert_eq!(
            config(|c| {
                c.metadata.max_doc_bytes = 65_536;
                c.search.batch_size = MAX_SEARCH_BATCH_SIZE;
                c.search.max_batches = MAX_SEARCH_BATCHES;
                c.search.max_share_roots = MAX_SEARCH_SHARE_ROOTS;
            }),
            None
        );
        let invalid: [(Change, &str); 6] = [
            (
                |c| c.metadata.max_doc_bytes = 65_537,
                "metadata.max_doc_bytes must be between 1 and 65536, not 65537",
            ),
            (
                |c| c.metadata.max_doc_bytes = 0,
                "metadata.max_doc_bytes must be between 1 and 65536, not 0",
            ),
            (
                |c| c.search.max_share_roots = 10_001,
                "search.max_share_roots must be between 1 and 10000, not 10001",
            ),
            (
                |c| c.search.batch_size = 1_001,
                "search.batch_size must be between 1 and 1000, not 1001",
            ),
            (
                |c| c.search.batch_size = 0,
                "search.batch_size must be between 1 and 1000, not 0",
            ),
            (
                |c| c.search.max_batches = 21,
                "search.max_batches must be between 1 and 20, not 21",
            ),
        ];
        for (change, message) in invalid {
            let err = config(change).unwrap_or_default();
            assert!(err.contains(message), "{err}");
        }
    }

    #[test]
    fn clamd_must_accept_the_largest_file_request_upload() {
        let roles: RoleSet = "worker".parse().unwrap();
        let mut c = Config::default();
        c.database.url = Some(SecretString::from("postgres://h/db".to_owned()));
        c.blob.endpoint = Some("https://s3".into());
        c.blob.access_key_id = Some("k".into());
        c.blob.secret_access_key = Some(SecretString::from("s".to_owned()));
        assert_eq!(
            c.virus_scan.max_stream_bytes,
            c.file_requests.max_file_bytes
        );
        c.virus_scan.max_stream_bytes = 100 << 20;
        let err = c.validate_for(&roles).unwrap_err().to_string();
        assert!(err.contains("virus_scan.max_stream_bytes"), "{err}");
        c.file_requests.max_file_bytes = 100 << 20;
        c.validate_for(&roles).unwrap();
    }

    #[test]
    fn the_quarantine_sweep_needs_a_positive_age() {
        let roles: RoleSet = "worker".parse().unwrap();
        let mut c = Config::default();
        c.database.url = Some(SecretString::from("postgres://h/db".to_owned()));
        c.blob.endpoint = Some("https://s3".into());
        c.blob.access_key_id = Some("k".into());
        c.blob.secret_access_key = Some(SecretString::from("s".to_owned()));
        c.validate_for(&roles).unwrap();
        c.virus_scan.quarantine_max_age_hours = 0;
        let err = c.validate_for(&roles).unwrap_err().to_string();
        assert!(err.contains("virus_scan.quarantine_max_age_hours"), "{err}");
    }

    #[test]
    fn the_pyloros_client_secret_is_a_secret() {
        jailed(|jail| {
            jail.create_file("rd.toml", "[authz.pyloros]\nclient_secret = \"s3cr3t\"\n")?;
            let err = Config::load(Some(Path::new("rd.toml")))
                .unwrap_err()
                .to_string();
            assert!(err.contains("authz.pyloros.client_secret"), "{err}");
            assert!(!err.contains("s3cr3t"), "{err}");
            Ok(())
        });
        jailed(|jail| {
            jail.create_file("pyloros-secret", "s3cr3t\n")?;
            jail.set_env(
                "RUSTDRIVE_AUTHZ__PYLOROS__CLIENT_SECRET_FILE",
                "pyloros-secret",
            );
            let c = Config::load(None).unwrap();
            let secret = c.authz.pyloros.client_secret.as_ref().unwrap();
            assert_eq!(secret.expose_secret(), "s3cr3t");
            let shown = format!("{c:?} {}", serde_json::to_string(&c).unwrap());
            assert!(!shown.contains("s3cr3t"), "{shown}");
            Ok(())
        });
    }

    #[test]
    fn audit_url_defaults_to_the_main_url() {
        jailed(|jail| {
            jail.set_env("RUSTDRIVE_DATABASE__URL", "postgres://app@h/db");
            let c = Config::load(None).unwrap();
            let served = c.database.served_shard().unwrap();
            assert_eq!(served.audit_url(), "postgres://app@h/db");
            jail.create_file("audit-url", "postgres://audit@h/db\n")?;
            jail.set_env("RUSTDRIVE_DATABASE__AUDIT_URL_FILE", "audit-url");
            let c = Config::load(None).unwrap();
            let served = c.database.served_shard().unwrap();
            assert_eq!(served.audit_url(), "postgres://audit@h/db");
            Ok(())
        });
    }

    #[test]
    fn every_setting_is_documented() {
        let doc = include_str!("../../../../docs/operations.md");
        let missing: Vec<_> = documented_keys()
            .into_iter()
            .filter(|k| !doc.contains(&format!("`{k}`")))
            .collect();
        assert!(missing.is_empty(), "undocumented settings: {missing:?}");
    }

    #[test]
    fn the_protocol_roles_need_the_database_and_blob_storage() {
        let roles: RoleSet = "s3,dav".parse().unwrap();
        let mut c = Config::default();
        let err = c.validate_for(&roles).unwrap_err().to_string();
        for key in ["database.url", "blob.endpoint"] {
            assert!(err.contains(key), "{err}");
        }
        assert!(!err.contains("identity.issuer"), "{err}");
        c.database.url = Some(SecretString::from("postgres://h/db".to_owned()));
        c.blob.endpoint = Some("https://s3".into());
        c.blob.access_key_id = Some("k".into());
        c.blob.secret_access_key = Some(SecretString::from("s".to_owned()));
        c.validate_for(&roles).unwrap();
    }

    #[test]
    fn the_hooks_role_needs_only_its_token() {
        let roles: RoleSet = "hooks".parse().unwrap();
        let mut c = Config::default();
        let err = c.validate_for(&roles).unwrap_err().to_string();
        assert!(err.contains("hooks.token"), "{err}");
        for key in ["database.url", "blob.endpoint", "identity.issuer", "kms."] {
            assert!(!err.contains(key), "{err}");
        }
        c.hooks.token = Some(SecretString::from(HOOKS_TOKEN.to_owned()));
        c.validate_for(&roles).unwrap();
    }

    /// The database and blob settings every storage role needs.
    fn with_storage(mut c: Config) -> Config {
        c.database.url = Some(SecretString::from("postgres://h/db".to_owned()));
        c.blob.endpoint = Some("https://s3".into());
        c.blob.access_key_id = Some("k".into());
        c.blob.secret_access_key = Some(SecretString::from("s".to_owned()));
        c
    }

    /// Task 1.1: `sites.domain` has no default and the sites role needs it, with the database
    /// and blob storage but no identity settings; it must be a lower-case DNS name.
    #[test]
    fn the_sites_role_needs_a_valid_domain() {
        let roles: RoleSet = "sites".parse().unwrap();
        assert_eq!(Config::default().sites.domain, None);
        let err = Config::default()
            .validate_for(&roles)
            .unwrap_err()
            .to_string();
        for key in ["sites.domain", "database.url", "blob.endpoint"] {
            assert!(err.contains(key), "{err}");
        }
        assert!(!err.contains("identity.issuer"), "{err}");
        let mut c = with_storage(Config::default());
        c.sites.domain = Some("Sites.Example".into());
        let err = c.validate_for(&roles).unwrap_err().to_string();
        assert!(err.contains("sites.domain"), "{err}");
        c.sites.domain = Some("sites.localhost".into());
        c.validate_for(&roles).unwrap();
        c.sites.cache_seconds = 61;
        let err = c.validate_for(&roles).unwrap_err().to_string();
        assert!(err.contains("sites.cache_seconds"), "{err}");
    }

    /// Decisions C7 and C26: a worker needs the endpoints of its IPFS mode.
    #[test]
    fn ipfs_modes_need_their_endpoints_on_workers() {
        let worker: RoleSet = "worker".parse().unwrap();
        let mut c = with_storage(Config::default());
        c.validate_for(&worker).unwrap();
        c.ipfs.mode = ipfs::IpfsMode::Cluster;
        let err = c.validate_for(&worker).unwrap_err().to_string();
        assert!(
            err.contains("ipfs.rpc_url") && err.contains("ipfs.cluster_url"),
            "{err}"
        );
        c.ipfs.rpc_url = Some("http://kubo:5001".into());
        c.ipfs.cluster_url = Some("kubo:9094".into());
        let err = c.validate_for(&worker).unwrap_err().to_string();
        assert!(err.contains("ipfs.cluster_url must be"), "{err}");
        c.ipfs.cluster_url = Some("http://ipfs-cluster:9094".into());
        c.validate_for(&worker).unwrap();
        c.ipfs.ipns_lifetime_hours = 0;
        assert!(c.validate_for(&worker).is_err());
    }

    /// Decisions C10, C11 and C26: workers need the wallet, API nodes its address, the bundler
    /// transport its bundler.
    #[test]
    fn arweave_modes_need_the_wallet_and_their_endpoints() {
        let worker: RoleSet = "worker".parse().unwrap();
        let api: RoleSet = "api".parse().unwrap();
        let mut c = with_storage(Config::default());
        c.identity.issuer = Some("https://id.example.com".into());
        c.arweave.mode = arweave::ArweaveMode::Bundler;
        let err = c.validate_for(&worker).unwrap_err().to_string();
        for key in [
            "arweave.gateway_url",
            "arweave.bundler_url",
            "arweave.wallet_file",
        ] {
            assert!(err.contains(key), "{err}");
        }
        assert!(!err.contains("arweave.wallet_address"), "{err}");
        let err = c.validate_for(&api).unwrap_err().to_string();
        assert!(err.contains("arweave.wallet_address"), "{err}");
        assert!(!err.contains("arweave.wallet_file"), "{err}");
        c.arweave.gateway_url = Some("https://arweave.net".into());
        c.arweave.bundler_url = Some("https://upload.ardrive.io".into());
        c.arweave.wallet_file = Some("/run/secrets/wallet.json".into());
        c.arweave.wallet_address = Some("addr".into());
        c.validate_for(&worker).unwrap();
        c.validate_for(&api).unwrap();
        c.publishing.confirmation_ttl_seconds = 30;
        let err = c.validate_for(&api).unwrap_err().to_string();
        assert!(err.contains("publishing.confirmation_ttl_seconds"), "{err}");
    }

    /// AI pipeline AI2: a node does not start with AI insights half configured.
    #[test]
    fn ai_needs_a_notice_and_the_worker_a_key() {
        let worker: RoleSet = "worker".parse().unwrap();
        let api: RoleSet = "api".parse().unwrap();
        let mut c = with_storage(Config::default());
        c.identity.issuer = Some("https://id.example.com".into());
        c.validate_for(&worker).unwrap();
        c.ai.enabled = true;
        c.ai.base_url = Some("https://llm.example.com/v1".into());
        c.ai.provider_id = Some("example".into());
        c.ai.models.chat = Some("chat".into());
        c.ai.models.vision = Some("vision".into());
        c.ai.models.ocr = Some("ocr".into());
        let err = c.validate_for(&worker).unwrap_err().to_string();
        assert!(err.contains("ai.provider_notice"), "{err}");
        assert!(err.contains("ai.api_key"), "{err}");
        let err = c.validate_for(&api).unwrap_err().to_string();
        assert!(err.contains("ai.provider_notice"), "{err}");
        assert!(!err.contains("ai.api_key"), "{err}");
        c.ai.provider_notice = Some("Nothing is stored.".into());
        c.validate_for(&api).unwrap();
        assert!(c.validate_for(&worker).is_err(), "without a key");
        c.ai.api_key = Some("k".to_owned().into());
        c.validate_for(&worker).unwrap();
        c.ai.base_url = Some("http://llm.example.com/v1".into());
        let err = c.validate_for(&api).unwrap_err().to_string();
        assert!(err.contains("ai.base_url"), "{err}");
    }

    #[test]
    fn the_cluster_token_is_a_secret() {
        figment::Jail::expect_with(|jail| {
            jail.create_file("rustdrive.toml", "[ipfs]\ncluster_token = \"t\"\n")?;
            let err = Config::load(Some(Path::new("rustdrive.toml"))).unwrap_err();
            assert!(err.to_string().contains("ipfs.cluster_token"), "{err}");
            jail.create_file("token", "cluster-secret\n")?;
            jail.set_env("RUSTDRIVE_IPFS__CLUSTER_TOKEN_FILE", "token");
            let c = Config::load(None).unwrap();
            let token = c.ipfs.cluster_token.as_ref().unwrap().expose_secret();
            assert_eq!(token, "cluster-secret");
            Ok(())
        });
    }

    /// A token long enough for `hooks.token`.
    const HOOKS_TOKEN: &str = "0123456789abcdef0123456789abcdef";

    /// Regression: a blank token used to start the hooks role, which then accepted an empty
    /// `Hello` token.
    #[test]
    fn a_blank_or_short_hooks_token_is_refused() {
        jailed(|jail| {
            let roles: RoleSet = "hooks".parse().unwrap();
            jail.create_file("empty-token", "\n")?;
            jail.set_env("RUSTDRIVE_HOOKS__TOKEN_FILE", "empty-token");
            let err = Config::load(None)
                .unwrap()
                .validate_for(&roles)
                .unwrap_err();
            assert!(
                matches!(&err, ConfigError::Missing(keys) if keys == &["hooks.token"]),
                "{err}"
            );
            jail.set_env("RUSTDRIVE_HOOKS__TOKEN", "");
            let err = Config::load(None)
                .unwrap()
                .validate_for(&roles)
                .unwrap_err();
            assert!(
                matches!(&err, ConfigError::Missing(keys) if keys == &["hooks.token"]),
                "{err}"
            );
            jail.set_env("RUSTDRIVE_HOOKS__TOKEN", "   ");
            let err = Config::load(None)
                .unwrap()
                .validate_for(&roles)
                .unwrap_err();
            assert!(matches!(err, ConfigError::Missing(_)), "{err}");
            jail.set_env("RUSTDRIVE_HOOKS__TOKEN", "t0ken");
            let err = Config::load(None)
                .unwrap()
                .validate_for(&roles)
                .unwrap_err();
            assert!(err.to_string().contains("at least 32 bytes"), "{err}");
            jail.set_env("RUSTDRIVE_HOOKS__TOKEN", HOOKS_TOKEN);
            Config::load(None).unwrap().validate_for(&roles).unwrap();
            Ok(())
        });
    }

    #[test]
    fn a_role_calling_the_hooks_role_needs_the_token() {
        jailed(|jail| {
            jail.set_env("RUSTDRIVE_HOOKS__ENDPOINT", "hooks:7070");
            let c = Config::load(None).unwrap();
            let roles: RoleSet = "api".parse().unwrap();
            let err = c.validate_for(&roles).unwrap_err().to_string();
            assert!(err.contains("hooks.token"), "{err}");
            jail.create_file("hooks-token", "t0ken\n")?;
            jail.set_env("RUSTDRIVE_HOOKS__TOKEN_FILE", "hooks-token");
            let c = Config::load(None).unwrap();
            assert_eq!(c.hooks.token.as_ref().unwrap().expose_secret(), "t0ken");
            let shown = format!("{c:?} {}", serde_json::to_string(&c).unwrap());
            assert!(!shown.contains("t0ken"), "{shown}");
            Ok(())
        });
    }

    #[test]
    fn phase_five_settings_have_their_defaults_and_bounds() {
        jailed(|jail| {
            let c = Config::load(None).unwrap();
            assert_eq!(c.hooks.listen.port(), 7070);
            assert_eq!(c.hooks.pre_commit_budget_ms, 2000);
            assert_eq!(c.webhooks.failure_window_hours, 24);
            assert_eq!(c.egress.timeout_seconds, 10);
            assert!(!c.egress.is_relaxed());
            assert_eq!(c.changes.watch_settings().max_streams_per_principal, 10);
            let roles: RoleSet = "hooks".parse().unwrap();
            for (key, value) in [
                ("RUSTDRIVE_HOOKS__MAX_COMPONENT_BYTES", "0"),
                ("RUSTDRIVE_WEBHOOKS__DISPATCH_INTERVAL_MS", "1"),
                ("RUSTDRIVE_EGRESS__TIMEOUT_SECONDS", "121"),
                ("RUSTDRIVE_CHANGES__WATCH_KEEPALIVE_SECONDS", "0"),
            ] {
                jail.clear_env();
                jail.set_env("RUSTDRIVE_HOOKS__TOKEN", HOOKS_TOKEN);
                jail.set_env(key, value);
                let err = Config::load(None)
                    .unwrap()
                    .validate_for(&roles)
                    .unwrap_err()
                    .to_string();
                let setting = key["RUSTDRIVE_".len()..].to_lowercase().replace("__", ".");
                assert!(err.contains(&setting), "{key}: {err}");
            }
            Ok(())
        });
    }

    #[test]
    fn protocol_settings_have_their_defaults_and_bounds() {
        jailed(|jail| {
            let c = Config::load(None).unwrap();
            assert_eq!(c.s3.region, "us-east-1");
            assert_eq!(c.s3.multipart_expiry_hours, 168);
            assert!(!c.dav.allow_insecure_http);
            assert_eq!(c.dav.max_lock_seconds, 3600);
            assert_eq!(c.dav.safe_save_window_seconds, 30);
            assert_eq!(c.dav.gateway_settings().safe_save_window_seconds, 30);
            assert_eq!(c.access_keys.cache_seconds, 30);
            assert_eq!(c.access_keys.failed_auth_per_window, 10);
            jail.set_env("RUSTDRIVE_DAV__ALLOW_INSECURE_HTTP", "true");
            jail.set_env("RUSTDRIVE_DAV__MAX_LOCK_SECONDS", "0");
            let c = Config::load(None).unwrap();
            assert!(c.dav.allow_insecure_http);
            let err = c.ensure_protocol_limits_in_range().unwrap_err();
            assert!(err.to_string().contains("dav.max_lock_seconds"), "{err}");
            jail.set_env("RUSTDRIVE_DAV__MAX_LOCK_SECONDS", "60");
            jail.set_env("RUSTDRIVE_DAV__SAFE_SAVE_WINDOW_SECONDS", "601");
            let c = Config::load(None).unwrap();
            let err = c.ensure_protocol_limits_in_range().unwrap_err();
            assert!(
                err.to_string().contains("dav.safe_save_window_seconds"),
                "{err}"
            );
            jail.set_env("RUSTDRIVE_DAV__SAFE_SAVE_WINDOW_SECONDS", "0");
            let c = Config::load(None).unwrap();
            assert_eq!(c.dav.safe_save_window_seconds, 0);
            c.ensure_protocol_limits_in_range().unwrap();
            jail.set_env("RUSTDRIVE_S3__REGION", "US East");
            let c = Config::load(None).unwrap();
            let err = c.ensure_protocol_limits_in_range().unwrap_err();
            assert!(err.to_string().contains("s3.region"), "{err}");
            Ok(())
        });
    }
}
