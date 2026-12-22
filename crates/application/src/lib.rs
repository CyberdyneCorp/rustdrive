//! Use cases and the ports they depend on.
//!
//! Adapters and interfaces depend on this crate; this crate depends only on `rustdrive-domain`
//! (and the pure `rustdrive-crypto`, decision A1). Every external system (object store,
//! database, identity provider, KMS) is reached through a port in [`ports`], so it can be
//! swapped or mocked (decision D1).
//!
//! - [`ports`]: one trait per file; [`uow`] groups the transactional ones.
//! - [`usecases`]: what interfaces call, with [`usecases::Services`] holding the ports.
//! - [`context`], [`error`], [`auth`]: the caller, the error type, token → context.
//! - [`metadata_schemas`]: the JSON Schema validator adapter (in-process, no I/O).
//! - `fakes` (feature `fakes`): in-memory implementations of every port.
//! - `rebac_contract` (feature `fakes`): the contract suite every `RebacPort` adapter passes.
//! - [`credentials`]: who an S3 or WebDAV credential acts as (phase 4a).
//! - [`metrics`]: Prometheus metric names and recorders shared by the interfaces (phase 7).
//! - [`webhooks`]: webhook signing secrets (phase 5).
//! - [`publishing`]: what IPFS and Arweave ports may carry (phase 6, decision C27);
//!   [`confirmations`]: two-step confirmation tokens (C8); [`ipfs`]: the local CID builder.
//! - [`consistency`]: the read consistency of the request being served (phase 7, S7).
//! - [`trace_context`]: W3C trace context carried into jobs and hook runs (phase 7, S13).
//! - [`operator`]: the read-only operator API's use cases (tui-console K11–K14).
//! - [`quota`]: storage accounting, quota refusals and level events (quotas Q8–Q13).
//! - [`retention`]: retention and legal hold settings.
//! - [`thumbnails`]: thumbnail settings and the repository's contract suite.
//! - [`insights`]: AI insight settings and the repositories' contract suite.

pub mod audit;
pub mod auth;
pub mod authz;
pub mod confirmations;
pub mod consistency;
pub mod content;
pub mod context;
pub mod credentials;
pub mod error;
pub mod insights;
pub mod ipfs;
pub mod jobs;
pub mod metadata_schemas;
pub mod metrics;
pub mod operator;
pub mod outbox;
pub mod ports;
pub mod publishing;
pub mod quota;
#[cfg(any(test, feature = "fakes"))]
pub mod rebac_contract;
pub mod retention;
pub mod tenancy;
pub mod thumbnails;
pub mod trace_context;
pub mod uow;
pub mod usecases;
pub mod webhooks;

#[cfg(any(test, feature = "fakes"))]
pub mod fakes;

pub use context::RequestContext;
pub use error::{AppError, ErrorCode, ProblemExtra, SchemaViolation};
pub use ports::blob_store::{
    BlobError, BlobStore, ByteRange, ByteStream, CompletedPart, ListPage, ObjectInfo, UploadId,
};
pub use ports::health::{HealthProbe, ProbeError};
pub use uow::{Tx, UnitOfWork};
// Phase 7 (S7): read transactions that may run on a replica.
pub use uow::{InvalidWalPosition, PrimaryRead, ReadConsistency, ReadTarget, ReadTx, WalPosition};
pub use usecases::{Services, Settings};
