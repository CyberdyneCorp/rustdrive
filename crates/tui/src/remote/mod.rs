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
