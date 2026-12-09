//! Header names and fixed values of the API, including the tus 1.0 protocol headers.

/// Selects another organization listed in the token's `orgs` claim.
pub const TENANT: &str = "x-rustdrive-tenant";
/// Makes a JSON create request safe to retry for 24 hours (decision A14: uploads ignore it).
pub const IDEMPOTENCY_KEY: &str = "idempotency-key";
/// Request correlation ID, echoed on every response.
pub const REQUEST_ID: &str = "x-request-id";
/// ID of the file an upload created or updated, on the final tus `PATCH` and on `HEAD`.
pub const FILE_ID: &str = "rustdrive-file-id";
/// tus: every chunk but the last must be a multiple of this many bytes (decision A7).
pub const CHUNK_MULTIPLE: &str = "rustdrive-chunk-multiple";
/// The password of a password-protected share link, on every `/v1/s/{token}` request.
pub const LINK_PASSWORD: &str = "rustdrive-link-password";
/// The primary's WAL position after a request's writes, when read replicas are configured;
/// sent back on reads for read-your-writes (phase 7, docs/api/conventions.md).
pub const CONSISTENCY: &str = "x-rustdrive-consistency";

/// tus protocol headers.
pub mod tus {
    pub const RESUMABLE: &str = "tus-resumable";
    pub const VERSION: &str = "tus-version";
    pub const EXTENSION: &str = "tus-extension";
    pub const MAX_SIZE: &str = "tus-max-size";
    pub const UPLOAD_OFFSET: &str = "upload-offset";
    pub const UPLOAD_LENGTH: &str = "upload-length";
    pub const UPLOAD_METADATA: &str = "upload-metadata";
    /// The only protocol version served.
    pub const PROTOCOL_VERSION: &str = "1.0.0";
    /// Extensions served.
    pub const EXTENSIONS: &str = "creation,termination";
    /// Content type of a `PATCH` chunk.
    pub const CHUNK_CONTENT_TYPE: &str = "application/offset+octet-stream";
    /// `Upload-Metadata` keys (values are base64, as tus requires).
    pub mod metadata {
        /// Folder to create the file in (with `name`).
        pub const PARENT_ID: &str = "parentId";
        pub const NAME: &str = "name";
        /// Existing file to add a version to (instead of `parentId` and `name`).
        pub const FILE_ID: &str = "fileId";
        pub const MIME_TYPE: &str = "mimeType";
    }
}
