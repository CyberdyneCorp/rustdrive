//! Ports: one narrow trait per file (decision D1, streams.md section 1).
//!
//! Two kinds:
//! - **Transactional repositories** (`*_repo`, `version_*`, `event_*`, `job_queue`,
//!   `idempotency_store`): methods take `&mut self` and run inside one database transaction,
//!   reached through [`crate::uow::Tx`]. Every method takes the [`TenantId`] it acts on, except
//!   the few cross-tenant work lists of singletons, which say so.
//! - **Services** (`blob_store`, `kms`, `auth`, `authz`, `audit_log`, `singleton_lock`,
//!   `hook_runner`, `clock`, `id_gen`, `health`): shared `Arc<dyn ..>` objects outside any
//!   transaction.
//!
//! Each trait has one Postgres (or other) adapter in its own file, and an in-memory fake in
//! `crate::fakes` (feature `fakes`).
//!
//! [`TenantId`]: rustdrive_domain::TenantId

pub mod audit_log;
pub mod auth;
pub mod authz;
pub mod blob_repo;
pub mod blob_store;
pub mod clock;
pub mod drive_repo;
pub mod event_reader;
pub mod event_writer;
pub mod health;
pub mod hook_runner;
pub mod id_gen;
pub mod idempotency_store;
pub mod job_queue;
pub mod kms;
pub mod page;
pub mod singleton_lock;
pub mod star_repo;
pub mod tenant_repo;
pub mod tree_repo;
pub mod upload_repo;
pub mod version_history;
pub mod version_writer;

pub use audit_log::AuditLog;
pub use auth::AuthPort;
pub use authz::AuthzPort;
pub use blob_repo::BlobRepo;
pub use blob_store::BlobStore;
pub use clock::Clock;
pub use drive_repo::DriveRepo;
pub use event_reader::EventReader;
pub use event_writer::EventWriter;
pub use health::HealthProbe;
pub use hook_runner::HookRunner;
pub use id_gen::IdGen;
pub use idempotency_store::IdempotencyStore;
pub use job_queue::JobQueue;
pub use kms::Kms;
pub use page::{Page, PageCursor, PageRequest};
pub use singleton_lock::SingletonLock;
pub use star_repo::StarRepo;
pub use tenant_repo::TenantRepo;
pub use tree_repo::TreeRepo;
pub use upload_repo::UploadRepo;
pub use version_history::VersionHistory;
pub use version_writer::VersionWriter;
