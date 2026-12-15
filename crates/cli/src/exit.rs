//! Exit codes (decisions D-4b.4 and C11): the one table every command maps its outcome
//! through, documented in `docs/cli.md`.
//!
//! | Code | Meaning |
//! | --- | --- |
//! | 0 | Success |
//! | 1 | Any other failure |
//! | 2 | Usage error (clap's own exit code) |
//! | 3 | Not signed in, or the session or token was refused (HTTP 401) |
//! | 4 | Permission denied (HTTP 403) |
//! | 5 | Gone, such as an expired change-feed cursor (HTTP 410) |
//! | 6 | Verification failed (`audit verify`) |
//! | 7 | Storage quota exceeded (HTTP 507) |

use std::fmt;
use std::process::ExitCode;

use rustdrive_client::auth::AuthError;
use rustdrive_client::types::problem::QuotaScope;
use rustdrive_client::types::{ErrorCode, Problem};

use crate::pretty::human_size;

/// How a command ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Success,
    Failure,
    Usage,
    Unauthenticated,
    Forbidden,
    Gone,
    VerificationFailed,
    QuotaExceeded,
}

impl Exit {
    /// Every exit code, in the order of their codes (0, 1, ...). A new variant fails to compile
    /// in [`Exit::code`] and [`Exit::title`]; add it here too (a test checks the codes are
    /// `0..ALL.len()`, and `docs/cli.md`'s table is compared with this list).
    pub const ALL: [Exit; 8] = [
        Exit::Success,
        Exit::Failure,
        Exit::Usage,
        Exit::Unauthenticated,
        Exit::Forbidden,
        Exit::Gone,
        Exit::VerificationFailed,
        Exit::QuotaExceeded,
    ];

    pub fn code(self) -> u8 {
        match self {
            Exit::Success => 0,
            Exit::Failure => 1,
            Exit::Usage => 2,
            Exit::Unauthenticated => 3,
            Exit::Forbidden => 4,
            Exit::Gone => 5,
            Exit::VerificationFailed => 6,
            Exit::QuotaExceeded => 7,
        }
    }

    /// A short summary of the outcome: the `title` of a `--json` error the server did not
    /// describe with problem+json, and the start of each row of `docs/cli.md`'s table.
    pub fn title(self) -> &'static str {
        match self {
            Exit::Success => "Success",
            Exit::Failure => "Failure",
            Exit::Usage => "Usage error",
            Exit::Unauthenticated => "Not signed in",
            Exit::Forbidden => "Permission denied",
            Exit::Gone => "Gone",
            Exit::VerificationFailed => "Verification failed",
            Exit::QuotaExceeded => "Storage quota exceeded",
        }
    }

    /// The exit code of an HTTP error status.
    pub fn for_status(status: u16) -> Self {
        match status {
            401 => Exit::Unauthenticated,
            403 => Exit::Forbidden,
            410 => Exit::Gone,
            507 => Exit::QuotaExceeded,
            _ => Exit::Failure,
        }
    }

    /// The exit code of a failed API call: by its status, or 1 when no answer arrived.
    pub fn for_error(err: &rustdrive_client::Error) -> Self {
        err.status().map_or(Exit::Failure, Self::for_status)
    }

    /// The exit code of a failed sign-in or token refresh.
    pub fn for_auth_error(err: &AuthError) -> Self {
        match err {
            AuthError::NotLoggedIn { .. } | AuthError::SessionExpired => Exit::Unauthenticated,
            AuthError::Http(err) => Self::for_error(err),
            _ => Exit::Failure,
        }
    }
}

impl From<Exit> for ExitCode {
    fn from(exit: Exit) -> Self {
        ExitCode::from(exit.code())
    }
}

/// A failed command: its exit code, the message for stderr and, when the server answered with
/// problem+json, that problem (printed as is under `--json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub exit: Exit,
    pub message: String,
    pub problem: Option<Box<Problem>>,
}

impl Failure {
    pub fn new(exit: Exit, message: impl Into<String>) -> Self {
        Self {
            exit,
            message: message.into(),
            problem: None,
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<rustdrive_client::Error> for Failure {
    /// A problem+json answer prints its title and detail; other errors their description.
    fn from(err: rustdrive_client::Error) -> Self {
        let message = err
            .problem()
            .map_or_else(|| err.to_string(), problem_message);
        Self {
            problem: err.problem().cloned().map(Box::new),
            ..Self::new(Exit::for_error(&err), message)
        }
    }
}

/// A problem's title and detail; a quota refusal names its scope and the free space instead.
fn problem_message(problem: &Problem) -> String {
    if let Some(message) = quota_message(problem) {
        return message;
    }
    match &problem.detail {
        Some(detail) => format!("{}: {detail}", problem.title),
        None => problem.title.clone(),
    }
}

/// `quota_exceeded` with its figures: whose limit was reached, what is free and what the write
/// needed. `None` without figures (the anonymous file-request route sends none).
fn quota_message(problem: &Problem) -> Option<String> {
    if problem.code != ErrorCode::QuotaExceeded {
        return None;
    }
    let (scope, limit, used) = (problem.scope?, problem.limit_bytes?, problem.used_bytes?);
    let whose = match scope {
        QuotaScope::Tenant => "the organization's storage is full",
        QuotaScope::User => "your storage cap is reached",
    };
    let needed = problem.required_bytes.map_or_else(String::new, |bytes| {
        format!(", {} needed", human_size(bytes))
    });
    Some(format!(
        "storage quota exceeded: {whose}: {} free of {}{needed}",
        human_size(limit.saturating_sub(used)),
        human_size(limit)
    ))
}

impl From<AuthError> for Failure {
    fn from(err: AuthError) -> Self {
        let problem = match &err {
            AuthError::Http(http) => http.problem().cloned().map(Box::new),
            _ => None,
        };
        Self {
            problem,
            ..Self::new(Exit::for_auth_error(&err), err.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_map_to_the_documented_codes() {
        let table = [
            (401, 3),
            (403, 4),
            (410, 5),
            (507, 7),
            (404, 1),
            (500, 1),
            (400, 1),
        ];
        for (status, code) in table {
            assert_eq!(Exit::for_status(status).code(), code, "{status}");
        }
        assert_eq!(Exit::Usage.code(), 2);
        assert_eq!(Exit::VerificationFailed.code(), 6);
        assert_eq!(Exit::QuotaExceeded.code(), 7);
    }

    #[test]
    fn all_lists_every_code_once_in_order() {
        let codes: Vec<u8> = Exit::ALL.iter().map(|e| e.code()).collect();
        let expected: Vec<u8> = (0..).take(Exit::ALL.len()).collect();
        assert_eq!(codes, expected);
    }

    #[test]
    fn auth_failures_that_need_a_login_are_3() {
        let not_logged_in = AuthError::NotLoggedIn {
            server: "https://d".into(),
        };
        assert_eq!(Exit::for_auth_error(&not_logged_in), Exit::Unauthenticated);
        assert_eq!(
            Exit::for_auth_error(&AuthError::SessionExpired),
            Exit::Unauthenticated
        );
        assert_eq!(
            Exit::for_auth_error(&AuthError::AccessDenied),
            Exit::Failure
        );
        let failure = Failure::from(not_logged_in);
        assert!(failure.message.contains("rustdrive login"), "{failure}");
    }

    #[test]
    fn http_errors_keep_their_status_code() {
        let err = rustdrive_client::Error::UnexpectedStatus {
            status: 403,
            body: String::new(),
        };
        assert_eq!(Failure::from(err).exit, Exit::Forbidden);
        let err = rustdrive_client::Error::InvalidRequest("bad".into());
        assert_eq!(Failure::from(err).exit, Exit::Failure);
    }

    fn problem(status: u16, code: ErrorCode, title: &str, detail: &str) -> Problem {
        Problem {
            kind: "about:blank".into(),
            title: title.into(),
            status,
            code,
            detail: Some(detail.into()),
            instance: Some("req-1".into()),
            offset: None,
            violations: None,
            users: None,
            reason: None,
            mismatch: None,
            balance: None,
            required: None,
            scope: None,
            limit_bytes: None,
            used_bytes: None,
            required_bytes: None,
        }
    }

    fn api_error(problem: Problem) -> rustdrive_client::Error {
        rustdrive_client::Error::Api(Box::new(rustdrive_client::ApiError {
            problem,
            retry_after: None,
        }))
    }

    #[test]
    fn a_problem_answer_is_kept_whole() {
        let problem = problem(
            403,
            ErrorCode::Forbidden,
            "Forbidden",
            "this operation needs write access",
        );
        let failure = Failure::from(api_error(problem.clone()));
        assert_eq!(failure.exit, Exit::Forbidden);
        assert_eq!(
            failure.message,
            "Forbidden: this operation needs write access"
        );
        assert_eq!(failure.problem.as_deref(), Some(&problem));
    }

    #[test]
    fn a_quota_refusal_is_exit_7_naming_the_scope_and_the_free_space() {
        let gib = 1 << 30;
        let mut refused = problem(
            507,
            ErrorCode::QuotaExceeded,
            "Insufficient Storage",
            "the organization's storage limit is reached",
        );
        refused.scope = Some(QuotaScope::Tenant);
        refused.limit_bytes = Some(100 * gib);
        refused.used_bytes = Some(99 * gib);
        refused.required_bytes = Some(2 * gib);
        let failure = Failure::from(api_error(refused.clone()));
        assert_eq!(failure.exit, Exit::QuotaExceeded);
        assert_eq!(
            failure.message,
            "storage quota exceeded: the organization's storage is full: 1.0 GiB free of \
             100.0 GiB, 2.0 GiB needed"
        );
        refused.scope = Some(QuotaScope::User);
        refused.used_bytes = Some(101 * gib);
        refused.required_bytes = None;
        assert_eq!(
            Failure::from(api_error(refused)).message,
            "storage quota exceeded: your storage cap is reached: 0 B free of 100.0 GiB"
        );
    }

    #[test]
    fn a_quota_refusal_without_figures_keeps_the_servers_detail() {
        let anonymous = problem(
            507,
            ErrorCode::QuotaExceeded,
            "Insufficient Storage",
            "storage is full",
        );
        let failure = Failure::from(api_error(anonymous));
        assert_eq!(failure.exit.code(), 7);
        assert_eq!(failure.message, "Insufficient Storage: storage is full");
    }
}
