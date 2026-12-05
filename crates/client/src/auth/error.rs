//! Why signing in, refreshing or signing out failed.

/// An error of the [`auth`](crate::auth) module.
#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    /// No stored session for this server.
    #[error("not signed in to {server}; run `rustdrive login`")]
    NotLoggedIn { server: String },
    /// The user denied the device authorization request (`access_denied`).
    #[error("the sign-in request was denied")]
    AccessDenied,
    /// The device code expired before the user approved it (`expired_token`).
    #[error("the sign-in code expired before it was approved")]
    ExpiredCode,
    /// The refresh token is missing, expired or revoked (`invalid_grant`): sign in again.
    #[error("the session has expired; run `rustdrive login`")]
    SessionExpired,
    /// Any other OAuth error answer.
    #[error("the authorization server refused the request: {error}{}", .description.as_deref().map(|d| format!(" ({d})")).unwrap_or_default())]
    OAuth {
        error: String,
        description: Option<String>,
    },
    /// The server or the issuer published unusable or insecure authorization settings.
    #[error("authorization discovery failed: {0}")]
    Discovery(String),
    /// The token store could not be read or written.
    #[error("token store: {0}")]
    Store(String),
    /// Transport errors and answers that are not OAuth errors.
    #[error(transparent)]
    Http(#[from] crate::Error),
}

impl From<reqwest::Error> for AuthError {
    fn from(error: reqwest::Error) -> Self {
        Self::Http(crate::Error::Transport(error))
    }
}

impl AuthError {
    pub(crate) fn store(error: impl std::fmt::Display) -> Self {
        Self::Store(error.to_string())
    }
}
