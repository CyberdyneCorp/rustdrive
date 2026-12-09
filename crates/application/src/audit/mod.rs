//! The audit log (tasks 11.1 to 11.3, decision A3).
//!
//! - [`chain`]: canonical entry JSON (RFC 8785), `SHA-256(prev_hash ‖ JCS(entry))`, checkpoint
//!   messages.
//! - [`writer`]: the singleton that appends chain entries for committed audited events and
//!   signs checkpoints.
//! - [`checkpoint`]: when a tenant's head is signed, and the signing itself (Ed25519 through
//!   the KMS).
//! - [`verify`]: recomputes a chain, requires checkpoint coverage under [`VerifyPolicy`], and
//!   reports the first sequence that fails.
//! - [`admin`]: the list, export and verify use cases behind `drive.admin.audit`.
//! - [`anchors`]: verification of checkpoint anchors on Arweave (phase 6, decision C14).
//! - [`periodic`]: the `audit.verify` singleton, verifying every chain incrementally (phase 7,
//!   decision S14).
//!
//! Which actions are audited is decided where events are written: kinds whose
//! [`EventKind::always_audited`](rustdrive_domain::EventKind::always_audited) is set, plus
//! events a use case flags with `NewEvent::audited`.

pub mod admin;
pub mod anchors;
pub mod chain;
pub mod checkpoint;
pub mod periodic;
pub mod verify;
pub mod writer;

#[cfg(test)]
mod tests;

pub use anchors::{AnchorReport, AnchorStatus};
pub use checkpoint::CheckpointPolicy;
pub use periodic::{
    AuditVerifyProgress, Broken, FailureReason, PeriodicVerify, PeriodicVerifyPorts,
    VerifyFailures, VerifyProgress, VerifyStatus,
};
pub use verify::{VerifyPolicy, VerifyReport, verify_chain};
pub use writer::{AuditWriter, DEFAULT_BATCH, TickReport, WRITER_LOCK, WriterSettings};
