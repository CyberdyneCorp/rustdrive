//! Signing in over 4b's `auth` module: the session `rustdrive login` stored, the device flow
//! for the login screen (its session saved to the same store), and `GET /v1/me`.

use rustdrive_client::Client;
use rustdrive_client::auth::{AuthError, LoginOptions, TokenSource, start_login};

use super::{HttpConfig, HttpRemote, lock};
use crate::remote::{Caller, DeviceCode, RemoteError, RemoteResult};

/// The stored session for the configured server; `None` when there is none.
pub(super) fn stored_session(
    http: &reqwest::Client,
    config: &HttpConfig,
) -> RemoteResult<Option<TokenSource>> {
    match TokenSource::load(http.clone(), config.store.clone(), &config.server) {
        Ok(source) => Ok(Some(source)),
        Err(AuthError::NotLoggedIn { .. }) => Ok(None),
        Err(error) => Err(remote_error(error)),
    }
}

/// How the UI reacts to a sign-in failure.
pub(super) fn remote_error(error: AuthError) -> RemoteError {
    let message = error.to_string();
    match error {
        AuthError::NotLoggedIn { .. } | AuthError::SessionExpired => RemoteError::Unauthenticated,
        AuthError::AccessDenied => RemoteError::Forbidden { message },
        // The token endpoint answers 400 for an expired code and other OAuth errors.
        AuthError::ExpiredCode | AuthError::OAuth { .. } => RemoteError::Rejected {
            status: 400,
            message,
        },
        AuthError::Discovery(_) => RemoteError::Protocol { message },
        AuthError::Store(_) => RemoteError::Local { message },
        AuthError::Http(error) => error.into(),
    }
}

impl HttpRemote {
    /// Discovers the issuer through the server and starts a device authorization. Only the URL
    /// and user code leave: the device code stays in [`HttpRemote::pending`].
    pub(super) async fn begin_login(&self) -> RemoteResult<DeviceCode> {
        let options = LoginOptions {
            server: self.config.server.clone(),
            ..LoginOptions::default()
        };
        let pending = start_login(&self.http, &options)
            .await
            .map_err(remote_error)?;
        let authorization = pending.authorization();
        let code = DeviceCode {
            verification_uri: authorization.verification_uri.clone(),
            verification_uri_complete: authorization.verification_uri_complete.clone(),
            user_code: authorization.user_code.clone(),
            expires_in: std::time::Duration::from_secs(authorization.expires_in),
        };
        *lock(&self.pending) = Some(pending);
        Ok(code)
    }

    /// Waits for the user's decision, saves the session where `rustdrive login` would, and
    /// signs in with it.
    pub(super) async fn complete_login(&self) -> RemoteResult<()> {
        let pending = lock(&self.pending)
            .take()
            .ok_or_else(|| RemoteError::Protocol {
                message: "no sign-in is in progress".into(),
            })?;
        let session = pending.finish().await.map_err(remote_error)?;
        self.config.store.save(&session).map_err(remote_error)?;
        let source = TokenSource::load(
            self.http.clone(),
            self.config.store.clone(),
            &self.config.server,
        )
        .map_err(remote_error)?;
        *self.tokens.lock().await = Some(source);
        Ok(())
    }
}

/// `GET /v1/me`: who the caller is and which product permissions they hold.
pub(super) async fn me(client: &Client) -> RemoteResult<Caller> {
    let me = client.get_me().await?;
    Ok(Caller {
        subject: me.subject,
        permissions: me.permissions.into_iter().collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_in_failures_map_to_the_reaction_the_ui_needs() {
        let server = || "https://drive.example.com".to_owned();
        assert_eq!(
            remote_error(AuthError::NotLoggedIn { server: server() }),
            RemoteError::Unauthenticated
        );
        assert_eq!(
            remote_error(AuthError::SessionExpired),
            RemoteError::Unauthenticated
        );
        assert!(matches!(
            remote_error(AuthError::AccessDenied),
            RemoteError::Forbidden { .. }
        ));
        assert!(matches!(
            remote_error(AuthError::ExpiredCode),
            RemoteError::Rejected { status: 400, .. }
        ));
        assert!(matches!(
            remote_error(AuthError::Discovery("insecure".into())),
            RemoteError::Protocol { .. }
        ));
        assert!(matches!(
            remote_error(AuthError::Store("locked".into())),
            RemoteError::Local { .. }
        ));
        let unavailable = rustdrive_client::Error::UnexpectedStatus {
            status: 503,
            body: String::new(),
        };
        assert_eq!(
            remote_error(AuthError::Http(unavailable)),
            RemoteError::Unavailable { retry_after: None }
        );
    }
}
