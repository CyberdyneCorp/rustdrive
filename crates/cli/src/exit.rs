//! Exit codes (decisions D-4b.4 and C11): the one table every command maps its outcome
//! through, documented in `docs/cli.md`.
//!
//! | Code | Meaning |
//! | --- | --- |
//! | 0 | Success |
//! | 1 | Any other failure, including a command not implemented yet |
//! | 2 | Usage error (clap's own exit code) |
//! | 3 | Not signed in, or the session or token was refused (HTTP 401) |
//! | 4 | Permission denied (HTTP 403) |
//! | 5 | Gone, such as an expired change-feed cursor (HTTP 410) |
//! | 6 | Verification failed (`audit verify`) |

use std::fmt;
use std::process::ExitCode;

use rustdrive_client::auth::AuthError;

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
}

impl Exit {
    pub fn code(self) -> u8 {
        match self {
            Exit::Success => 0,
            Exit::Failure => 1,
            Exit::Usage => 2,
            Exit::Unauthenticated => 3,
            Exit::Forbidden => 4,
            Exit::Gone => 5,
            Exit::VerificationFailed => 6,
        }
    }

    /// The exit code of an HTTP error status.
    pub fn for_status(status: u16) -> Self {
        match status {
            401 => Exit::Unauthenticated,
            403 => Exit::Forbidden,
            410 => Exit::Gone,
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

/// A failed command: its exit code and the message for stderr.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub exit: Exit,
    pub message: String,
}

impl Failure {
    pub fn new(exit: Exit, message: impl Into<String>) -> Self {
        Self {
            exit,
            message: message.into(),
        }
    }

    /// The answer of a command whose handler has not landed yet.
    pub fn not_implemented(command: &str) -> Self {
        Self::new(Exit::Failure, format!("`{command}` is not implemented yet"))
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
        let message = match err.problem() {
            Some(p) => match &p.detail {
                Some(detail) => format!("{}: {detail}", p.title),
                None => p.title.clone(),
            },
            None => err.to_string(),
        };
        Self::new(Exit::for_error(&err), message)
    }
}

impl From<AuthError> for Failure {
    fn from(err: AuthError) -> Self {
        Self::new(Exit::for_auth_error(&err), err.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_map_to_the_documented_codes() {
        let table = [(401, 3), (403, 4), (410, 5), (404, 1), (500, 1), (400, 1)];
        for (status, code) in table {
            assert_eq!(Exit::for_status(status).code(), code, "{status}");
        }
        assert_eq!(Exit::Usage.code(), 2);
        assert_eq!(Exit::VerificationFailed.code(), 6);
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
}
