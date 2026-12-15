//! Simple and resumable (tus) uploads: hash, encrypt, stage, commit (tasks 7.1 to 7.4).
//!
//! # Simple upload ([`simple_upload`])
//!
//! At most [`Settings::simple_upload_max_bytes`](crate::Settings) (32 MiB) in one request. The
//! body is read into memory and hashed first, so the content gets a convergent DEK; if the
//! tenant already holds the content (same locator), nothing is written to the blob store at
//! all. Otherwise it is staged and copied to the upload's own blob key before the commit
//! transaction, so no transaction (and no tenant gate) is held across blob-store work. Content
//! in a confidential folder gets a random DEK and no locator, so it never dedups.
//!
//! # Resumable upload ([`create_upload`], [`append_chunk`], [`upload_progress`],
//! [`terminate_upload`])
//!
//! tus 1.0 with the creation and termination extensions. Every chunk but the last is a whole
//! multiple of 5 MiB (decision A7), so a chunk always ends on a segment and part boundary and no
//! plaintext is ever carried between requests. The upload's durable state (`uploads` row) holds
//! the offset, the multipart upload and its parts, the random DEK wrapped by the tenant KEK, and
//! the encryptor and SHA-256 checkpoint sealed under that KEK: any node can take the next
//! chunk. A chunk holds the upload's lease (taken in a short transaction, renewed while it
//! streams, `conflict` for a second request meanwhile), never a row lock or an open
//! transaction, and saves its checkpoint only while it still holds the lease at the offset it
//! started from.
//!
//! The final chunk uploads the last part and saves the upload as `committing`; the commit then
//! completes the multipart upload and commits. If the save fails, the previous checkpoint
//! stands and the client resends the chunk; if the commit fails, the client retries (`HEAD`
//! or an empty `PATCH` at the final offset), which runs it again from the durable state.
//!
//! # Commit
//!
//! One transaction: blob (inserted, or found by locator and reused), version, node (new file
//! or new current version), `file.created` or `version.created` event, after the pre-commit
//! hook accepted it. The tree's checks (live folder, free name, depth limit) run before any
//! copy. A simple upload copies its staged object to the blob key last before committing, and
//! only when its blob row was inserted, so a concurrent upload of the same content never
//! overwrites a blob it does not own. A resumable upload copies to its own blob key (fixed by
//! the upload, so a retry overwrites it) before its short commit transaction. A copy whose
//! commit failed is deleted, except a keyed one, which the next upload of that content reuses.
//! Staging is discarded after the commit.
//!
//! # Protocol uploads ([`stream_upload`], [`reuse_content`])
//!
//! S3 and WebDAV store a request body with [`stream_upload`]: a simple upload up to the limit,
//! else an internal resumable session fed the whole body (decision C8 of D-4a.6). S3
//! `CopyObject` adds a version sharing the source's blob with [`reuse_content`]. Both commit
//! like any upload.
//!
//! # Confidential folders ([`set_confidential`])
//!
//! Only a caller with manage access may change a folder's flag; a member who can write gets
//! 403. Uploads anywhere below a confidential folder never dedup.
//!
//! # Expiry ([`UploadExpiry`])
//!
//! A singleton removes uploads past their expiry (24 hours after creation by default): it
//! aborts their multipart upload, deletes their staging object and any uncommitted copy, and
//! drops the row. An upload whose cleanup fails is reported and retried on the next pass,
//! without holding up the others.

mod commit;
mod confidential;
mod expiry;
mod finish;
mod lease;
mod precheck;
mod resumable;
mod reuse;
mod simple;
mod state;
mod stream;
mod target;
#[cfg(any(test, feature = "fakes"))]
pub mod testing;
#[cfg(test)]
mod tests;

pub use confidential::set_confidential;
pub use expiry::UploadExpiry;
pub use precheck::{Room, precheck_write, room};
pub(crate) use resumable::reserves;
pub use resumable::{
    Chunk, CreateUpload, Progress, append_chunk, create_upload, terminate_upload, upload_progress,
};
pub use reuse::{ReuseContent, reuse_content};
pub use simple::{SimpleUpload, Uploaded, simple_upload, simple_upload_declared};
pub use stream::{StreamUpload, stream_upload};
pub(crate) use target::below_confidential_folder;
pub use target::target_from;
