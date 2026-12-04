//! The client's error type: problem+json answers become [`Error::Api`] with the server's stable
//! [`ErrorCode`]; everything else keeps the HTTP status so callers can still branch on it.

use std::time::Duration;

use reqwest::Response;
use reqwest::header::{CONTENT_TYPE, RETRY_AFTER};
use rustdrive_api_types::{ErrorCode, Problem};

/// Media type of every Rustdrive error body.
const PROBLEM_JSON: &str = "application/problem+json";
/// Longest non-problem body kept in [`Error::UnexpectedStatus`], so a proxy's HTML error page
/// does not end up whole in logs.
const MAX_BODY_EXCERPT: usize = 512;
/// Most bytes of an error body read at all: far above any problem+json document, and it keeps a
/// large or endless body from a proxy out of memory.
const MAX_ERROR_BODY: usize = 64 * 1024;

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// A problem+json error answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    pub problem: Problem,
    /// From `Retry-After` (seconds form), sent with 429 `rate_limited` and with 503
    /// `role_claims_missing` and `unavailable`.
    pub retry_after: Option<Duration>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The server answered with problem+json; branch on `problem.code`.
    #[error("{} {} ({:?})", .0.problem.status, .0.problem.title, .0.problem.code)]
    Api(Box<ApiError>),
    /// An error status without a problem+json body (e.g. a proxy page, or any answer to `HEAD`).
    #[error("unexpected HTTP status {status}: {body}")]
    UnexpectedStatus { status: u16, body: String },
    /// A success answer whose body or headers are not what the API documents.
    #[error("unexpected response (HTTP {status}): {reason}")]
    InvalidResponse { status: u16, reason: String },
    /// The base URL cannot carry API paths, or a header value is not valid.
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    /// The server sent a page token it had already sent, so following it would never end.
    #[error("the server returned a page token it had already returned")]
    PageTokenRepeated,
    /// Connection, TLS, timeout or body transfer failure.
    #[error(transparent)]
    Transport(#[from] reqwest::Error),
}

impl Error {
    /// The HTTP status of an error answer; `None` when no answer arrived.
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Api(e) => Some(e.problem.status),
            Self::UnexpectedStatus { status, .. } | Self::InvalidResponse { status, .. } => {
                Some(*status)
            }
            Self::Transport(e) => e.status().map(|s| s.as_u16()),
            Self::InvalidRequest(_) | Self::PageTokenRepeated => None,
        }
    }

    /// The stable code of a problem+json answer.
    pub fn code(&self) -> Option<ErrorCode> {
        self.problem().map(|p| p.code)
    }

    pub fn problem(&self) -> Option<&Problem> {
        match self {
            Self::Api(e) => Some(&e.problem),
            _ => None,
        }
    }

    /// How long the server asked the caller to wait before retrying.
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Api(e) => e.retry_after,
            _ => None,
        }
    }

    /// Turns a non-success answer into an error, reading its body.
    pub(crate) async fn from_response(response: Response) -> Self {
        let status = response.status().as_u16();
        let is_problem = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with(PROBLEM_JSON));
        let retry_after = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse().ok())
            .map(Duration::from_secs);
        let body = match read_capped(response, MAX_ERROR_BODY).await {
            Ok(body) => body,
            Err(e) => return Self::Transport(e),
        };
        if is_problem && let Ok(problem) = serde_json::from_slice::<Problem>(&body) {
            return Self::Api(Box::new(ApiError {
                problem,
                retry_after,
            }));
        }
        Self::UnexpectedStatus {
            status,
            body: excerpt(&body),
        }
    }

    /// Drops the request URL from a transport error, for URLs that carry a secret (a share
    /// link or file request token), so the error can be logged.
    pub(crate) fn without_url(self) -> Self {
        match self {
            Self::Transport(e) => Self::Transport(e.without_url()),
            other => other,
        }
    }

    pub(crate) fn invalid_response(status: u16, reason: impl Into<String>) -> Self {
        Self::InvalidResponse {
            status,
            reason: reason.into(),
        }
    }
}

/// Reads at most `cap` bytes of the body, then drops the rest of it unread.
async fn read_capped(mut response: Response, cap: usize) -> reqwest::Result<Vec<u8>> {
    let mut body = Vec::new();
    while body.len() < cap
        && let Some(chunk) = response.chunk().await?
    {
        let room = cap - body.len();
        body.extend_from_slice(&chunk[..chunk.len().min(room)]);
    }
    Ok(body)
}

fn excerpt(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    match text.char_indices().nth(MAX_BODY_EXCERPT) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excerpt_keeps_short_bodies_and_cuts_long_ones() {
        assert_eq!(excerpt(b"bad gateway"), "bad gateway");
        let long = "é".repeat(MAX_BODY_EXCERPT + 10);
        let cut = excerpt(long.as_bytes());
        assert_eq!(cut.chars().count(), MAX_BODY_EXCERPT + 1);
        assert!(cut.ends_with('…'));
    }
}
