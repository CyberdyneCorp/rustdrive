//! Simple and resumable (tus) uploads: hash, encrypt, stage, commit (tasks 7.1 to 7.4).
//!
//! # Simple upload ([`simple_upload`])
//!
//! At most [`Settings::simple_upload_max_bytes`](crate::Settings) (32 MiB) in one request. The
//! body is read into memory and hashed first, so the content gets a convergent DEK and a keyed
//! object key; if the tenant already holds the content (same locator), nothing is written to
//! the blob store at all. Content in a confidential folder gets a random DEK, a random object
//! key and no locator, so it never dedups.
//!
//! # Resumable upload ([`create_upload`], [`append_chunk`], [`upload_progress`],
//! [`terminate_upload`])
//!
//! tus 1.0 with the creation and termination extensions. Every chunk but the last is a whole
//! multiple of 5 MiB (decision A7), so a chunk always ends on a segment and part boundary and no
//! plaintext is ever carried between requests. The upload's durable state (`uploads` row) holds
//! the offset, the multipart upload and its parts, the random DEK wrapped by the tenant KEK, and
//! the encryptor and SHA-256 checkpoint sealed under that KEK: any node can take
//! the next chunk. A chunk is appended under the row lock, so one upload never takes two chunks
//! at once.
//!
//! The final chunk completes the staging object and marks the upload `committing`; the commit
//! then runs in its own transaction. If that transaction fails, the client retries (`HEAD` or
//! an empty `PATCH` at the final offset), which runs the commit again from the durable state.
//!
//! # Commit
//!
//! One transaction: blob (inserted, or found by locator and reused), version, node (new file
//! or new current version), `file.created` or `version.created` event, after the pre-commit
//! hook accepted it. The staged object is copied to its blob key only when this upload's blob
//! row was inserted, so a concurrent upload of the same content never overwrites a blob it
//! does not own; staging is discarded after the commit.
//!
//! # Confidential folders ([`set_confidential`])
//!
//! Only a caller with manage access may change a folder's flag; a member who can write gets
//! 403. Uploads anywhere below a confidential folder never dedup.
//!
//! # Expiry ([`UploadExpiry`])
//!
//! A singleton removes uploads past their expiry (24 hours after creation by default): it
//! aborts their multipart upload, deletes their staging object and drops the row.

mod commit;
mod confidential;
mod expiry;
mod resumable;
mod simple;
mod state;
mod target;
#[cfg(any(test, feature = "fakes"))]
pub mod testing;
#[cfg(test)]
mod tests;

pub use confidential::set_confidential;
pub use expiry::UploadExpiry;
pub use resumable::{
    Chunk, CreateUpload, Progress, append_chunk, create_upload, terminate_upload, upload_progress,
};
pub use simple::{SimpleUpload, Uploaded, simple_upload};
pub use target::target_from;
