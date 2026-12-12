//! Signing in, staying signed in and signing out: the flows the CLI's `login`, `logout` and
//! every other command (and the TUI) run on top of discovery, the device grant and the store.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use super::device::DeviceAuthorization;
use super::discovery::{discover_server, require_secure};
use super::error::AuthError;
use super::lock;
use super::oidc::OidcClient;
use super::store::{TokenStore, server_key};
use super::tokens::Session;
use crate::Client;

/// The scopes `login` asks for unless told otherwise: identity, a refresh token, and the
/// read, write and share scopes of the API (not `rustdrive:admin`).
pub const DEFAULT_SCOPE: &str =
    "openid profile email roles offline_access rustdrive:read rustdrive:write rustdrive:share";
/// An access token this close to its expiry is refreshed before use.
const REFRESH_MARGIN: Duration = Duration::from_secs(60);

/// What `rustdrive login` was given.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoginOptions {
    /// The Rustdrive server's base URL.
    pub server: String,
    /// Overrides the issuer the server names.
    pub issuer: Option<String>,
    /// Overrides the client ID the server names.
    pub client_id: Option<String>,
    /// Space-separated scopes; [`DEFAULT_SCOPE`] when `None`.
    pub scope: Option<String>,
}

/// The scope of the tenant-admin and operator routes, asked for only by an admin sign-in.
const ADMIN_SCOPE: &str = "rustdrive:admin";

impl LoginOptions {
    /// The scopes to ask for: [`DEFAULT_SCOPE`], plus `rustdrive:admin` when `admin` (`rustdrive
    /// login --admin`, the TUI's admin sign-in). The issuer may grant less; callers read the
    /// issued scopes from `GET /v1/me`, never from this.
    pub fn login_scope(admin: bool) -> Option<String> {
        admin.then(|| format!("{DEFAULT_SCOPE} {ADMIN_SCOPE}"))
    }
}

/// A device authorization waiting for the user: show [`PendingLogin::authorization`], then
/// call [`PendingLogin::finish`].
#[derive(Debug)]
pub struct PendingLogin {
    oidc: OidcClient,
    server: String,
    authorization: DeviceAuthorization,
}

/// Discovers the issuer and client ID (unless both are given) and starts a device
/// authorization. The server must be HTTPS (or HTTP on loopback): it names the issuer, and it
/// receives the access token.
pub async fn start_login(
    http: &reqwest::Client,
    options: &LoginOptions,
) -> Result<PendingLogin, AuthError> {
    require_secure(&options.server)?;
    let (issuer, client_id) = resolve_client(http, options).await?;
    let oidc = OidcClient::discover(http.clone(), &issuer, client_id).await?;
    let scope = options.scope.as_deref().unwrap_or(DEFAULT_SCOPE);
    let authorization = oidc.start_device_authorization(scope).await?;
    Ok(PendingLogin {
        oidc,
        server: server_key(&options.server),
        authorization,
    })
}

/// The issuer and client ID: the overrides, else what the server's protected-resource document
/// names.
async fn resolve_client(
    http: &reqwest::Client,
    options: &LoginOptions,
) -> Result<(String, String), AuthError> {
    if let (Some(issuer), Some(client_id)) = (&options.issuer, &options.client_id) {
        return Ok((issuer.clone(), client_id.clone()));
    }
    let discovered = discover_server(http, &options.server).await?;
    let issuer = options.issuer.clone().unwrap_or(discovered.issuer);
    let client_id = options
        .client_id
        .clone()
        .or(discovered.client_id)
        .ok_or_else(|| {
            AuthError::Discovery(format!(
                "{} names no CLI client ID; pass one explicitly",
                options.server
            ))
        })?;
    Ok((issuer, client_id))
}

impl PendingLogin {
    /// The verification URL and user code to show.
    pub fn authorization(&self) -> &DeviceAuthorization {
        &self.authorization
    }

    /// Waits for the user's decision. The caller saves the session in its [`TokenStore`]; a
    /// denied or expired request returns an error and leaves nothing to save.
    pub async fn finish(self) -> Result<Session, AuthError> {
        let tokens = self.oidc.wait_for_device_token(&self.authorization).await?;
        Ok(Session {
            server: self.server,
            issuer: self.oidc.provider.issuer.clone(),
            client_id: self.oidc.client_id.clone(),
            tokens,
        })
    }
}

/// Fresh access tokens for one server's stored session, refreshed and saved as they rotate.
#[derive(Debug)]
pub struct TokenSource {
    http: reqwest::Client,
    store: Arc<dyn TokenStore>,
    session: Session,
    /// Discovered on the first refresh.
    oidc: Option<OidcClient>,
}

impl TokenSource {
    /// The stored session for `server`; [`AuthError::NotLoggedIn`] without one. An insecure
    /// server is refused, as at login.
    pub fn load(
        http: reqwest::Client,
        store: Arc<dyn TokenStore>,
        server: &str,
    ) -> Result<Self, AuthError> {
        require_secure(server)?;
        let session = load_session(store.as_ref(), server)?;
        Ok(Self {
            http,
            store,
            session,
            oidc: None,
        })
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    /// The access token, refreshed first when it expires within a minute.
    pub async fn access_token(&mut self) -> Result<&str, AuthError> {
        if self.expiring() {
            self.refresh().await?;
        }
        Ok(&self.session.tokens.access_token)
    }

    /// Refreshes now (for instance after a 401) and saves the rotated tokens before returning,
    /// so a crash never loses the only valid refresh token.
    ///
    /// Another process (the CLI and the TUI share the stored session) may have rotated the
    /// tokens since this one loaded them. So the refresh holds the store's lock file, first
    /// adopts newer stored tokens (and stops there when their access token is fresh), and after
    /// an `invalid_grant` re-reads the store once more before reporting the session expired.
    pub async fn refresh(&mut self) -> Result<(), AuthError> {
        let _lock = match self.store.refresh_lock_path() {
            Some(path) => lock::acquire(&path).await,
            None => None,
        };
        if self.adopt_stored()? && !self.expiring() {
            return Ok(());
        }
        match self.refresh_at_issuer().await {
            Err(AuthError::SessionExpired) if self.adopt_stored()? => {
                if self.expiring() {
                    self.refresh_at_issuer().await
                } else {
                    Ok(())
                }
            }
            other => other,
        }
    }

    /// An API client for the session's server with a fresh access token.
    pub async fn client(&mut self) -> Result<Client, AuthError> {
        let token = self.access_token().await?.to_owned();
        Ok(Client::with_http(self.http.clone(), &self.session.server)?.with_token(token))
    }

    fn expiring(&self) -> bool {
        self.session
            .tokens
            .expires_within(SystemTime::now(), REFRESH_MARGIN)
    }

    /// Takes the stored session when it differs from the one in memory; `true` when it did.
    /// A session signed out meanwhile is [`AuthError::NotLoggedIn`].
    fn adopt_stored(&mut self) -> Result<bool, AuthError> {
        let stored = load_session(self.store.as_ref(), &self.session.server)?;
        if stored == self.session {
            return Ok(false);
        }
        if (&stored.issuer, &stored.client_id) != (&self.session.issuer, &self.session.client_id) {
            self.oidc = None;
        }
        self.session = stored;
        Ok(true)
    }

    /// One refresh-token grant at the issuer; the rotated tokens are saved before returning.
    async fn refresh_at_issuer(&mut self) -> Result<(), AuthError> {
        let oidc = match self.oidc.take() {
            Some(oidc) => oidc,
            None => {
                OidcClient::discover(
                    self.http.clone(),
                    &self.session.issuer,
                    self.session.client_id.clone(),
                )
                .await?
            }
        };
        let refreshed = oidc.refresh(&self.session.tokens).await;
        self.oidc = Some(oidc);
        self.session.tokens = refreshed?;
        self.store.save(&self.session)
    }
}

fn load_session(store: &dyn TokenStore, server: &str) -> Result<Session, AuthError> {
    store.load(server)?.ok_or_else(|| AuthError::NotLoggedIn {
        server: server_key(server),
    })
}

/// Forgets the server's session, then revokes its refresh token. The local session is gone
/// even when revocation fails: an error then means only that the refresh token may stay valid
/// for whoever holds a copy. `Ok(false)`: there was no session.
pub async fn logout(
    http: &reqwest::Client,
    store: &dyn TokenStore,
    server: &str,
) -> Result<bool, AuthError> {
    let Some(session) = store.load(server)? else {
        return Ok(false);
    };
    store.delete(server)?;
    if let Some(refresh_token) = &session.tokens.refresh_token {
        let oidc = OidcClient::discover(http.clone(), &session.issuer, session.client_id).await?;
        oidc.revoke_refresh_token(refresh_token).await?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_admin_sign_in_asks_for_the_admin_scope() {
        assert_eq!(LoginOptions::login_scope(false), None);
        assert!(!DEFAULT_SCOPE.contains(ADMIN_SCOPE));
        let admin = LoginOptions::login_scope(true).expect("a scope");
        assert!(admin.starts_with(DEFAULT_SCOPE), "{admin}");
        assert!(
            admin.split(' ').any(|scope| scope == ADMIN_SCOPE),
            "{admin}"
        );
    }
}
