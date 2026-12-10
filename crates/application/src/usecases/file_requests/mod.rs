//! Upload-only file requests (file-requests spec, design D-2.6 and D-2.7, tasks 6.1 to 6.6).
//!
//! # Management ([`create_request`], [`list_requests`], [`update_request`], [`delete_request`])
//!
//! A caller with `write` on a folder creates a request on it and gets its token once; Postgres
//! keeps only the token's SHA-256. The creator (while they keep `write`) and callers with
//! `manage` on the folder list, change, close and delete it; anyone else who can read the
//! folder gets 403, and a caller who cannot read it 404 (A15).
//!
//! # The token ([`open_request`], [`upload_to_request`])
//!
//! The token is the only credential of `/v1/r/{token}` and is resolved locally, never through
//! the `ReBAC` graph (B8), except for one check: the creator must still hold `write` on the
//! folder, or the request answers 410 like a closed one. The token reads the request's title,
//! instructions and limits and uploads into it; it lists, reads, overwrites and deletes
//! nothing.
//!
//! # Uploads
//!
//! One streamed request per file, with bounded memory:
//!
//! 1. rate limits per client address and per request (429 with `Retry-After`);
//! 2. the request must be open (410), and a request that requires sign-in needs a signed-in
//!    uploader (401);
//! 3. the type is sniffed from the first 4 KiB of the content, never taken from the client
//!    alone (415), and the body is encrypted to staging under a random key while it streams,
//!    failing at the size limit (413);
//! 4. the uploader's subfolder `<name> <YYYY-MM-DD>` is found or created in the folder;
//! 5. one transaction locks the request, re-checks the count and total size (413), inserts the
//!    file quarantined with a collision-free name, records the upload and queues its
//!    `virus_scan` job. The scan releases it with `file.created` and
//!    `file_request.upload_received`, or deletes it.
//!
//! Uploads never dedup: an anonymous uploader learns nothing about the tenant's content.

mod manage;
mod naming;
mod public;
mod sniff;
mod token;
mod upload;

#[cfg(test)]
mod tests;

pub use manage::{
    NewFileRequest, RequestChanges, create_request, delete_request, list_requests, update_request,
};
pub use public::open_request;
pub use token::{CreatedRequest, TOKEN_BYTES};
pub use upload::{RequestUploadCmd, unknown_request_upload, upload_to_request};

/// Deployment-wide settings of file requests (`file_requests` config section).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRequestSettings {
    /// Origin of the web app that serves `/r/{token}`; links are `/r/{token}` without it.
    pub public_base_url: Option<String>,
    /// Largest file one upload may carry, whatever the request allows.
    pub max_file_bytes: u64,
    /// Uploads per minute from one client address, across requests.
    pub uploads_per_minute: u32,
    /// Uploads per minute into one request, from every client.
    pub request_uploads_per_minute: u32,
}

impl Default for FileRequestSettings {
    fn default() -> Self {
        Self {
            public_base_url: None,
            max_file_bytes: 1 << 30,
            uploads_per_minute: 10,
            request_uploads_per_minute: 60,
        }
    }
}
