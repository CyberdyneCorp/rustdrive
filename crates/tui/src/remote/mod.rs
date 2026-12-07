//! The calls the screens make to the server (decision D-4c.7 C3).
//!
//! Screens never call HTTP: their commands go through [`Remote`]. `remote/http/<area>.rs`
//! implements it over `rustdrive_client::Client`, one file per area, and [`fake::FakeRemote`]
//! serves the `update` and replay tests. Each area adds its methods in its own section of the
//! trait; the types here are view models, so a wire change stays in the HTTP implementation.

pub mod fake;
pub mod http;

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_client::types::ErrorCode;
use time::OffsetDateTime;
use uuid::Uuid;

pub type RemoteResult<T> = Result<T, RemoteError>;

/// What the screens may ask the server. Every answer only ever contains nodes the caller can
/// read: the server filters them, and implementations never add any back.
#[async_trait]
pub trait Remote: Send + Sync + fmt::Debug {
    // Files (browser): the remote pane.

    /// The root folder of the caller's personal drive.
    async fn personal_root(&self) -> RemoteResult<RemoteFolder>;

    /// The children of a folder the caller can read.
    async fn list_folder(&self, folder: Uuid) -> RemoteResult<Vec<RemoteEntry>>;

    // Content, sharing, search, feed and admin have no default answers: an implementation that
    // leaves one out (such as `HttpRemote` missing a forward to `http::content`) does not
    // compile, instead of answering "not supported" at run time.

    // Content (preview).

    /// A node's name, type, size and the metadata namespaces the caller may read.
    async fn file_details(&self, file: Uuid) -> RemoteResult<FileDetails>;

    /// The first `limit` bytes of a file's current version as text; `None` when they are not
    /// UTF-8.
    async fn read_text(&self, file: Uuid, limit: u64) -> RemoteResult<Option<String>>;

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

    // Search, feed and admin (the palette stream): search, activity and audit verify.

    /// The first page of files and folders matching a filter-language query, from every drive
    /// and share the caller reads (`GET /v1/files?q=`).
    async fn search(&self, query: &str) -> RemoteResult<SearchPage>;

    /// The next change-feed events after the activity feed's persisted cursor (decision
    /// D-4c.7 C10), waiting while the feed is quiet. The same events come back until
    /// [`Remote::commit_activity`], so a restart in between loses nothing. An empty batch
    /// means nothing arrived for a while: ask again.
    async fn next_activity(&self) -> RemoteResult<ActivityBatch>;

    /// Persists the cursor after the batch [`Remote::next_activity`] handed out last.
    async fn commit_activity(&self) -> RemoteResult<()>;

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

    /// Starts a device authorization: the URL and code to show.
    async fn start_login(&self) -> RemoteResult<DeviceCode> {
        unsupported("start_login")
    }

    /// Waits until the user approves the code [`Remote::start_login`] returned, then keeps the
    /// session, stored the way `rustdrive login` stores it.
    async fn finish_login(&self) -> RemoteResult<()> {
        unsupported("finish_login")
    }

    /// The signed-in caller (`GET /v1/me`).
    async fn me(&self) -> RemoteResult<Caller> {
        unsupported("me")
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

/// The default answer of a call an implementation does not offer.
fn unsupported<T>(call: &str) -> RemoteResult<T> {
    Err(RemoteError::Protocol {
        message: format!("{call} is not supported here"),
    })
}

/// A folder the browser can open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteFolder {
    pub id: Uuid,
    pub name: String,
    /// `None` for a drive's root folder.
    pub parent: Option<Uuid>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Folder,
    File,
    Shortcut,
}

/// One row of a remote listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEntry {
    pub id: Uuid,
    pub name: String,
    pub kind: EntryKind,
    /// Bytes of the current version; 0 for folders and shortcuts.
    pub size: u64,
    pub modified: OffsetDateTime,
    /// Files: the current version, which a download pins.
    pub version: Option<Uuid>,
    /// Shared with someone besides its owner. The REST listing does not say so yet, so the
    /// HTTP remote leaves it off (design D-4c.7 C13).
    pub shared: bool,
}

impl RemoteEntry {
    pub fn is_folder(&self) -> bool {
        self.kind == EntryKind::Folder
    }
}

/// One local directory, for the local pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFolder {
    pub path: PathBuf,
    /// Directories first, then files, each by name.
    pub entries: Vec<LocalEntry>,
}

/// One row of a local listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalEntry {
    pub name: String,
    pub is_dir: bool,
    /// Bytes; 0 for directories.
    pub size: u64,
    pub modified: Option<OffsetDateTime>,
}

/// What to show while the user approves a sign-in in a browser. It holds no credential: the
/// device code stays inside the implementation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceCode {
    pub verification_uri: String,
    /// The URL with the code filled in, when the authorization server offers one.
    pub verification_uri_complete: Option<String>,
    pub user_code: String,
    pub expires_in: Duration,
}

/// The signed-in caller, from `GET /v1/me`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    pub subject: String,
    /// They only decide which actions are offered; the server enforces them.
    pub permissions: BTreeSet<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Upload,
    Download,
}

/// One transfer of the queue, as saved between runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transfer {
    pub direction: Direction,
    /// The file's name on both sides.
    pub name: String,
    pub size: u64,
    /// The local file: the source of an upload, the destination of a download.
    pub local: PathBuf,
    /// The remote folder an upload goes into, or the remote file a download reads.
    pub remote: Uuid,
    /// Downloads: the file version read, so a download resumed later, even after a new
    /// version was written, never splices two versions. `None` for uploads.
    pub version: Option<Uuid>,
}

/// An upload started or resumed on the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Upload {
    pub id: Uuid,
    /// The server's offset: the next chunk starts here.
    pub offset: u64,
}

/// The outcome of one chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Step {
    /// Bytes transferred so far.
    pub offset: u64,
    /// The transfer is complete: the file exists at its destination.
    pub complete: bool,
}

/// One page of search results.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchPage {
    pub hits: Vec<SearchHit>,
    /// More results exist after this page.
    pub more: bool,
}

/// One search result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub id: Uuid,
    pub name: String,
    pub kind: EntryKind,
    /// Bytes of the current version; 0 for folders and shortcuts.
    pub size: u64,
    pub modified: OffsetDateTime,
}

/// What [`Remote::next_activity`] hands out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActivityBatch {
    /// In commit order.
    pub events: Vec<FeedEvent>,
    /// The persisted cursor had expired, so the feed restarted at its end and the changes in
    /// between are not delivered.
    pub missed: bool,
}

/// One change-feed event on a node the caller can read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedEvent {
    /// The event kind, such as `file.renamed` or `file_request.upload_received`.
    pub kind: String,
    pub at: OffsetDateTime,
    /// The subject who made the change; `None` for system changes.
    pub actor: Option<String>,
    pub file_id: Option<Uuid>,
    /// The node's name (the new one for a rename), when the event carries it.
    pub name: Option<String>,
    /// Set for `file_request.upload_received`: a notification for the request's owner.
    pub upload: Option<UploadReceived>,
}

/// A file arrived through one of the caller's file requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadReceived {
    /// The name the uploader gave, shown as given.
    pub uploader: String,
    /// The uploader was signed in; `false` for anonymous uploads.
    pub verified: bool,
    pub size: u64,
}

/// The outcome of audit-log verification.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuditReport {
    pub ok: bool,
    pub entries_checked: u64,
    pub checkpoints_checked: u64,
    /// The last sequence number verified.
    pub checked_through: Option<i64>,
    /// The first sequence number whose hash or checkpoint signature fails.
    pub first_failed_seq: Option<i64>,
    pub reason: Option<String>,
}

/// A failed remote call, classified the way the UI reacts to it.
///
/// `Unavailable` is never a denial: the authorization service (or another dependency) could not
/// answer, so the UI says so and offers a retry instead of hiding or refusing anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteError {
    /// 401: no valid session; the UI returns to the login screen.
    Unauthenticated,
    /// 403: the caller can read the node but lacks the permission the action needs.
    Forbidden { message: String },
    /// 404: no such node, or the caller cannot read it (the two are indistinguishable).
    NotFound,
    /// 503: a server dependency could not answer; retry later.
    Unavailable { retry_after: Option<Duration> },
    /// 429: too many requests; retry after the server's `Retry-After`.
    RateLimited { retry_after: Option<Duration> },
    /// Any other error answer, with the server's message for an inline form error.
    Rejected { status: u16, message: String },
    /// No answer arrived: connection, TLS or timeout.
    Unreachable { message: String },
    /// An answer the client could not use, or a request it could not build.
    Protocol { message: String },
    /// The local disk failed: a directory or file could not be read or written.
    Local { message: String },
}

impl fmt::Display for RemoteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unauthenticated => f.write_str("not signed in"),
            Self::Forbidden { message } => write!(f, "permission denied: {message}"),
            Self::NotFound => f.write_str("not found"),
            Self::Unavailable { retry_after } => {
                f.write_str("service unavailable")?;
                write_retry(f, *retry_after)
            }
            Self::RateLimited { retry_after } => {
                f.write_str("too many requests")?;
                write_retry(f, *retry_after)
            }
            Self::Rejected { status, message } => write!(f, "{message} (HTTP {status})"),
            Self::Unreachable { message } => write!(f, "server unreachable: {message}"),
            Self::Protocol { message } => write!(f, "unexpected server answer: {message}"),
            Self::Local { message } => write!(f, "local disk: {message}"),
        }
    }
}

impl std::error::Error for RemoteError {}

/// `; try again`, with the wait in whole seconds when the server gave one.
fn write_retry(f: &mut fmt::Formatter<'_>, retry_after: Option<Duration>) -> fmt::Result {
    match retry_after {
        Some(after) => write!(f, "; try again in {}s", after.as_secs().max(1)),
        None => f.write_str("; try again"),
    }
}

impl From<rustdrive_client::Error> for RemoteError {
    fn from(error: rustdrive_client::Error) -> Self {
        if let Some(problem) = error.problem() {
            let message = problem
                .detail
                .clone()
                .unwrap_or_else(|| problem.title.clone());
            return from_problem(problem.code, problem.status, message, error.retry_after());
        }
        match error.status() {
            Some(401) => Self::Unauthenticated,
            Some(429) => Self::RateLimited {
                retry_after: error.retry_after(),
            },
            Some(503) => Self::Unavailable { retry_after: None },
            Some(status) => Self::Rejected {
                status,
                message: error.to_string(),
            },
            None if matches!(error, rustdrive_client::Error::Transport(_)) => Self::Unreachable {
                message: error.to_string(),
            },
            None => Self::Protocol {
                message: error.to_string(),
            },
        }
    }
}

fn from_problem(
    code: ErrorCode,
    status: u16,
    message: String,
    retry_after: Option<Duration>,
) -> RemoteError {
    match code {
        ErrorCode::Unauthenticated => RemoteError::Unauthenticated,
        ErrorCode::Forbidden | ErrorCode::InsufficientScope => RemoteError::Forbidden { message },
        ErrorCode::NotFound => RemoteError::NotFound,
        ErrorCode::RateLimited => RemoteError::RateLimited { retry_after },
        ErrorCode::Unavailable | ErrorCode::RoleClaimsMissing => {
            RemoteError::Unavailable { retry_after }
        }
        _ if status == 503 => RemoteError::Unavailable { retry_after },
        _ => RemoteError::Rejected { status, message },
    }
}

// Content (preview) view models.

/// What the preview shows about a node besides its content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDetails {
    pub id: Uuid,
    pub name: String,
    pub kind: EntryKind,
    pub mime_type: Option<String>,
    /// Bytes of the current version; 0 for folders and shortcuts.
    pub size: u64,
    /// One document per namespace the caller may read, by namespace name.
    pub metadata: Vec<MetadataDoc>,
}

/// One metadata namespace's document, formatted as indented JSON for display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataDoc {
    pub namespace: String,
    pub json: String,
}

/// One annotation, ready to list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnotationRow {
    pub author: String,
    /// Where it points, such as `chars 3-9`, `page 2` or `0:01-0:04`.
    pub anchor: String,
    /// The body's `text`, or the whole body as compact JSON when it has none.
    pub text: String,
    pub resolved: bool,
}

// Sharing (share modal) view models.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubjectKind {
    User,
    Group,
    /// The whole organization.
    Org,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantRole {
    Viewer,
    Commenter,
    Editor,
    Owner,
}

/// A grant on a node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub id: Uuid,
    pub subject_kind: SubjectKind,
    /// A user's subject, a group's ID or the organization's ID.
    pub subject: String,
    pub role: GrantRole,
    /// Inherited from a folder above; only direct grants can be removed here.
    pub inherited: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewGrant {
    pub subject_kind: SubjectKind,
    pub subject: String,
    pub role: GrantRole,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkRole {
    View,
    Comment,
    Edit,
}

/// A share link as its managers see it; its URL is known only when it is created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareLink {
    pub id: Uuid,
    pub role: LinkRole,
    pub expires_at: Option<OffsetDateTime>,
    pub has_password: bool,
    pub max_downloads: Option<u32>,
    pub downloads: u32,
    pub revoked: bool,
}

/// The share-link form. The expiry is relative, so `update` needs no clock; the
/// implementation adds it to the current time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewLink {
    pub role: LinkRole,
    pub expires_in_days: Option<u32>,
    pub password: Option<Secret>,
    pub max_downloads: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedLink {
    pub link: ShareLink,
    pub url: String,
}

/// An upload-only file request on a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRequestRow {
    pub id: Uuid,
    pub title: String,
    pub expires_at: Option<OffsetDateTime>,
    pub closed: bool,
    pub uploads: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewFileRequest {
    pub title: String,
    pub expires_in_days: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedFileRequest {
    pub request: FileRequestRow,
    pub url: String,
}

/// `days` after `now`, the absolute expiry a relative one becomes. A date past what `time`
/// represents (year 9999) is refused as the server would refuse it (422), never a panic.
pub(crate) fn expiry_after(now: OffsetDateTime, days: u32) -> RemoteResult<OffsetDateTime> {
    now.checked_add(time::Duration::days(i64::from(days)))
        .ok_or_else(|| RemoteError::Rejected {
            status: 422,
            message: "the expiry is too far in the future".to_owned(),
        })
}

/// A value kept out of `Debug` output, such as a link password.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Characters, for a masked display.
    pub fn chars(&self) -> usize {
        self.0.chars().count()
    }

    pub fn push(&mut self, c: char) {
        self.0.push(c);
    }

    pub fn pop(&mut self) {
        self.0.pop();
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_client::types::Problem;

    use super::*;

    fn problem(code: ErrorCode, status: u16, detail: Option<&str>) -> rustdrive_client::Error {
        rustdrive_client::Error::Api(Box::new(rustdrive_client::ApiError {
            problem: Problem {
                kind: "about:blank".into(),
                title: "Title".into(),
                status,
                code,
                detail: detail.map(Into::into),
                instance: None,
                offset: None,
                violations: None,
                users: None,
                reason: None,
                mismatch: None,
                balance: None,
                required: None,
            },
            retry_after: Some(Duration::from_secs(3)),
        }))
    }

    #[test]
    fn problems_map_to_the_reaction_the_ui_needs() {
        let cases = [
            (
                ErrorCode::Unauthenticated,
                401,
                RemoteError::Unauthenticated,
            ),
            (ErrorCode::NotFound, 404, RemoteError::NotFound),
            (
                ErrorCode::Forbidden,
                403,
                RemoteError::Forbidden {
                    message: "no share right".into(),
                },
            ),
            (
                ErrorCode::InsufficientScope,
                403,
                RemoteError::Forbidden {
                    message: "no share right".into(),
                },
            ),
            (
                ErrorCode::NameConflict,
                409,
                RemoteError::Rejected {
                    status: 409,
                    message: "no share right".into(),
                },
            ),
        ];
        for (code, status, expected) in cases {
            assert_eq!(
                RemoteError::from(problem(code, status, Some("no share right"))),
                expected
            );
        }
    }

    #[test]
    fn an_unavailable_authorization_service_is_never_a_denial() {
        for code in [
            ErrorCode::Unavailable,
            ErrorCode::RoleClaimsMissing,
            ErrorCode::Internal,
        ] {
            let mapped = RemoteError::from(problem(code, 503, None));
            assert_eq!(
                mapped,
                RemoteError::Unavailable {
                    retry_after: Some(Duration::from_secs(3))
                }
            );
        }
    }

    #[test]
    fn rate_limiting_keeps_the_retry_after_for_the_warning() {
        let mapped = RemoteError::from(problem(ErrorCode::RateLimited, 429, None));
        assert_eq!(
            mapped,
            RemoteError::RateLimited {
                retry_after: Some(Duration::from_secs(3))
            }
        );
        assert_eq!(mapped.to_string(), "too many requests; try again in 3s");
        let bare = rustdrive_client::Error::UnexpectedStatus {
            status: 429,
            body: String::new(),
        };
        assert_eq!(
            RemoteError::from(bare).to_string(),
            "too many requests; try again"
        );
    }

    #[test]
    fn answers_without_a_problem_keep_their_status() {
        let unexpected = |status| rustdrive_client::Error::UnexpectedStatus {
            status,
            body: "<html>".into(),
        };
        assert_eq!(
            RemoteError::from(unexpected(401)),
            RemoteError::Unauthenticated
        );
        assert_eq!(
            RemoteError::from(unexpected(503)),
            RemoteError::Unavailable { retry_after: None }
        );
        assert!(matches!(
            RemoteError::from(unexpected(502)),
            RemoteError::Rejected { status: 502, .. }
        ));
        assert!(matches!(
            RemoteError::from(rustdrive_client::Error::PageTokenRepeated),
            RemoteError::Protocol { .. }
        ));
    }

    #[test]
    fn the_title_stands_in_for_a_missing_detail() {
        assert_eq!(
            RemoteError::from(problem(ErrorCode::Forbidden, 403, None)),
            RemoteError::Forbidden {
                message: "Title".into()
            }
        );
    }
}
