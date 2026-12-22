//! The drive area of [`crate::remote::Remote`] (decision K6): files, content, sharing, search,
//! transfers, sign-in, and the phase-4c palette's audit verify. The in-memory fake implements it
//! in `remote/fake.rs` and `remote/fake/<area>.rs`, the REST client in `remote/http/`.

use std::fmt;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use uuid::Uuid;

use super::{
    AnnotationRow, AuditReport, Caller, CreatedFileRequest, CreatedLink, DeviceCode, FileDetails,
    FileRequestRow, Grant, InsightsAnswer, LocalFolder, NewFileRequest, NewGrant, NewLink,
    RemoteEntry, RemoteFolder, RemoteResult, SearchPage, ShareLink, Step, StorageUsage,
    ThumbnailAnswer, Transfer, Upload, unsupported,
};

/// The drive calls the screens make. Every answer only ever contains nodes the caller can
/// read: the server filters them, and implementations never add any back.
#[async_trait]
pub trait DriveRemote: Send + Sync + fmt::Debug {
    // Files (browser): the remote pane.

    /// The root folder of the caller's personal drive.
    async fn personal_root(&self) -> RemoteResult<RemoteFolder>;

    /// The children of a folder the caller can read.
    async fn list_folder(&self, folder: Uuid) -> RemoteResult<Vec<RemoteEntry>>;

    // Content, sharing, search and audit verify have no default answers: an implementation that
    // leaves one out (such as `HttpRemote` missing a forward to `http::content`) does not
    // compile, instead of answering "not supported" at run time.

    // Content (preview).

    /// A node's name, type, size and the metadata namespaces the caller may read.
    async fn file_details(&self, file: Uuid) -> RemoteResult<FileDetails>;

    /// The first `limit` bytes of a file's current version as text; `None` when they are not
    /// UTF-8.
    async fn read_text(&self, file: Uuid, limit: u64) -> RemoteResult<Option<String>>;

    /// At most the first `limit` bytes of a file's current version (the preview's images).
    async fn read_bytes(&self, file: Uuid, limit: u64) -> RemoteResult<Vec<u8>> {
        let _ = (file, limit);
        unsupported("reading a file's bytes")
    }

    /// The thumbnail of a file's current version; ask only when `has_thumbnail` is true.
    async fn thumbnail(&self, file: Uuid) -> RemoteResult<ThumbnailAnswer>;

    /// The AI insights of a file, as far as they exist. Reading sends the file nowhere.
    async fn insights(&self, file: Uuid) -> RemoteResult<InsightsAnswer>;

    /// A file's annotations, oldest first.
    async fn annotations(&self, file: Uuid) -> RemoteResult<Vec<AnnotationRow>>;

    // Sharing (share modal): grants, share links and file requests of a node.

    /// The node's grants: direct ones and those inherited from its folders.
    async fn list_grants(&self, node: Uuid) -> RemoteResult<Vec<Grant>>;

    async fn add_grant(&self, node: Uuid, grant: NewGrant) -> RemoteResult<Grant>;

    /// Revokes a direct grant.
    async fn remove_grant(&self, node: Uuid, grant: Uuid) -> RemoteResult<()>;

    async fn list_links(&self, node: Uuid) -> RemoteResult<Vec<ShareLink>>;

    /// Creates a share link; the answer is the only time its URL is known.
    async fn create_link(&self, node: Uuid, link: NewLink) -> RemoteResult<CreatedLink>;

    async fn revoke_link(&self, link: Uuid) -> RemoteResult<()>;

    async fn list_file_requests(&self, folder: Uuid) -> RemoteResult<Vec<FileRequestRow>>;

    /// Creates an upload-only file request; the answer is the only time its URL is known.
    async fn create_file_request(
        &self,
        folder: Uuid,
        request: NewFileRequest,
    ) -> RemoteResult<CreatedFileRequest>;

    /// Closes a file request: its link stops accepting uploads; uploaded files stay.
    async fn close_file_request(&self, request: Uuid) -> RemoteResult<()>;

    // Search and audit verify (the palette stream; the activity feed is `FeedRemote`).

    /// The first page of files and folders matching a filter-language query, from every drive
    /// and share the caller reads (`GET /v1/files?q=`).
    async fn search(&self, query: &str) -> RemoteResult<SearchPage>;

    /// Home's Recent files tile (K5): the newest of the files changed since `since`, newest
    /// first, at most `limit` (`GET /v1/files?q=modified > "<since>"`).
    async fn recent_files(
        &self,
        since: time::OffsetDateTime,
        limit: usize,
    ) -> RemoteResult<Vec<crate::remote::SearchHit>> {
        let since = since
            .format(&time::format_description::well_known::Rfc3339)
            .map_err(|e| crate::remote::RemoteError::Protocol {
                message: e.to_string(),
            })?;
        let mut hits = self.search(&format!("modified > \"{since}\"")).await?.hits;
        hits.retain(|hit| hit.kind == crate::remote::EntryKind::File);
        hits.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.name.cmp(&b.name)));
        hits.truncate(limit);
        Ok(hits)
    }

    /// Runs server-side audit-log verification (`POST /v1/admin/audit/verify`); needs
    /// `drive.admin.audit`, which the server enforces.
    async fn verify_audit(&self) -> RemoteResult<AuditReport>;

    // The calls below have default answers ([`unsupported`]), so a test double that covers one
    // area (such as a remote that panics on listings) implements only that area and the
    // required calls above.

    // Files (browser): the local pane. The local disk is reached through the remote too, so
    // the tests replace both with the fake.

    /// A local directory's entries; `None` lists the directory the TUI started in.
    async fn list_local(&self, dir: Option<PathBuf>) -> RemoteResult<LocalFolder> {
        let _ = dir;
        unsupported("list_local")
    }

    // Auth (login): the device flow and the caller. Tokens stay inside the implementation;
    // nothing here returns one.

    /// Starts a device authorization: the URL and code to show. With `admin` it asks for the
    /// `rustdrive:admin` scope as well as the default scopes (decision K22).
    async fn start_login(&self, admin: bool) -> RemoteResult<DeviceCode> {
        let _ = admin;
        unsupported("start_login")
    }

    /// Waits until the user approves the code [`DriveRemote::start_login`] returned, then keeps the
    /// session, stored the way `rustdrive login` stores it.
    async fn finish_login(&self) -> RemoteResult<()> {
        unsupported("finish_login")
    }

    /// The signed-in caller (`GET /v1/me`).
    async fn me(&self) -> RemoteResult<Caller> {
        unsupported("me")
    }

    /// The organization's storage figures and the caller's (`GET /v1/usage`): the Files
    /// status line and Home's usage tile.
    async fn usage(&self) -> RemoteResult<StorageUsage> {
        unsupported("usage")
    }

    // Transfers (queue). Uploads resume through the tus resume cache shared with the CLI;
    // downloads read one pinned version into a partial file and resume from its length.

    /// Starts or resumes the upload of `source` as `name` into `folder`: the upload and the
    /// server's offset to send from.
    async fn start_upload(&self, source: &Path, folder: Uuid, name: &str) -> RemoteResult<Upload> {
        let _ = (source, folder, name);
        unsupported("start_upload")
    }

    /// Sends the next chunk of `source` from `offset`.
    async fn upload_chunk(&self, source: &Path, upload: Uuid, offset: u64) -> RemoteResult<Step> {
        let _ = (source, upload, offset);
        unsupported("upload_chunk")
    }

    /// Discards an unfinished upload on the server and in the resume cache: `upload` when this
    /// run knows it, else the one the resume cache names for `transfer` (after a restart or a
    /// failure). Nothing to discard is fine.
    async fn cancel_upload(&self, transfer: &Transfer, upload: Option<Uuid>) -> RemoteResult<()> {
        let _ = (transfer, upload);
        unsupported("cancel_upload")
    }

    /// Where a download continues: the bytes already in the partial file this TUI keeps for
    /// `transfer`, named after the file version so no other file is taken for one. An existing
    /// destination is refused: downloads never overwrite a local file.
    async fn start_download(&self, transfer: &Transfer) -> RemoteResult<u64> {
        let _ = transfer;
        unsupported("start_download")
    }

    /// Fetches the next chunk of `transfer`'s file version from `offset` into its partial
    /// file, and moves that to the destination after the last one, never over an existing file.
    async fn download_chunk(&self, transfer: &Transfer, offset: u64) -> RemoteResult<Step> {
        let _ = (transfer, offset);
        unsupported("download_chunk")
    }

    /// Removes the partial file of a cancelled download.
    async fn cancel_download(&self, transfer: &Transfer) -> RemoteResult<()> {
        let _ = transfer;
        unsupported("cancel_download")
    }

    /// The unfinished transfers an earlier run saved.
    async fn load_queue(&self) -> RemoteResult<Vec<Transfer>> {
        unsupported("load_queue")
    }

    /// Saves the unfinished transfers, replacing what was saved.
    async fn save_queue(&self, transfers: Vec<Transfer>) -> RemoteResult<()> {
        let _ = transfers;
        unsupported("save_queue")
    }
}
