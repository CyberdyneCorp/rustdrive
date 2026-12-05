//! The calls the screens make to the server (decision D-4c.7 C3).
//!
//! Screens never call HTTP: their commands go through [`Remote`]. `remote/http/<area>.rs`
//! implements it over `rustdrive_client::Client`, one file per area, and [`fake::FakeRemote`]
//! serves the `update` and replay tests. Each area adds its methods in its own section of the
//! trait; the types here are view models, so a wire change stays in the HTTP implementation.

pub mod fake;
pub mod http;

use std::fmt;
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

    // The calls below have default answers ([`unsupported`]), so a test double that covers one
    // area (such as a remote that panics on listings) implements only that area.

    // Content (preview).

    /// A node's name, type, size and the metadata namespaces the caller may read.
    async fn file_details(&self, file: Uuid) -> RemoteResult<FileDetails> {
        let _ = file;
        unsupported("file_details")
    }

    /// The first `limit` bytes of a file's current version as text; `None` when they are not
    /// UTF-8.
    async fn read_text(&self, file: Uuid, limit: u64) -> RemoteResult<Option<String>> {
        let _ = (file, limit);
        unsupported("read_text")
    }

    /// A file's annotations, oldest first.
    async fn annotations(&self, file: Uuid) -> RemoteResult<Vec<AnnotationRow>> {
        let _ = file;
        unsupported("annotations")
    }

    // Sharing (share modal): grants, share links and file requests of a node.

    /// The node's grants: direct ones and those inherited from its folders.
    async fn list_grants(&self, node: Uuid) -> RemoteResult<Vec<Grant>> {
        let _ = node;
        unsupported("list_grants")
    }

    async fn add_grant(&self, node: Uuid, grant: NewGrant) -> RemoteResult<Grant> {
        let _ = (node, grant);
        unsupported("add_grant")
    }

    /// Revokes a direct grant.
    async fn remove_grant(&self, node: Uuid, grant: Uuid) -> RemoteResult<()> {
        let _ = (node, grant);
        unsupported("remove_grant")
    }

    async fn list_links(&self, node: Uuid) -> RemoteResult<Vec<ShareLink>> {
        let _ = node;
        unsupported("list_links")
    }

    /// Creates a share link; the answer is the only time its URL is known.
    async fn create_link(&self, node: Uuid, link: NewLink) -> RemoteResult<CreatedLink> {
        let _ = (node, link);
        unsupported("create_link")
    }

    async fn revoke_link(&self, link: Uuid) -> RemoteResult<()> {
        let _ = link;
        unsupported("revoke_link")
    }

    async fn list_file_requests(&self, folder: Uuid) -> RemoteResult<Vec<FileRequestRow>> {
        let _ = folder;
        unsupported("list_file_requests")
    }

    /// Creates an upload-only file request; the answer is the only time its URL is known.
    async fn create_file_request(
        &self,
        folder: Uuid,
        request: NewFileRequest,
    ) -> RemoteResult<CreatedFileRequest> {
        let _ = (folder, request);
        unsupported("create_file_request")
    }

    /// Closes a file request: its link stops accepting uploads; uploaded files stay.
    async fn close_file_request(&self, request: Uuid) -> RemoteResult<()> {
        let _ = request;
        unsupported("close_file_request")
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
    /// Shared with someone besides its owner.
    pub shared: bool,
}

impl RemoteEntry {
    pub fn is_folder(&self) -> bool {
        self.kind == EntryKind::Folder
    }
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
