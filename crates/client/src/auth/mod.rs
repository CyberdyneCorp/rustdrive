//! Signing in from a terminal (decision D-4b.5 C10), shared by the CLI and the TUI.
//!
//! - **Discovery**: [`discover_server`] reads the server's protected-resource document
//!   (RFC 9728) for the issuer and the CLI's client ID; [`OidcClient::discover`] reads the
//!   issuer's OpenID configuration for its endpoints.
//! - **Login**: the OAuth device authorization grant (RFC 8628). [`start_login`] returns the
//!   verification URL and user code to show; [`PendingLogin::finish`] polls until the user
//!   approves, denies, or the code expires.
//! - **Tokens**: [`TokenSource`] hands out a fresh access token, refreshing it (with refresh
//!   token rotation) shortly before it expires and saving the new tokens; [`logout`] forgets
//!   them and revokes the refresh token (RFC 7009).
//! - **Storage**: [`TokenStore`] with the OS keychain ([`KeyringStore`]) and a file readable
//!   only by the user ([`FileTokenStore`]); [`default_store`] picks the keychain when one works,
//!   still reading (and then moving) a session left in the file ([`KeychainFirstStore`]).
//!   Refreshes take an advisory lock file and re-read the store first, so processes sharing a
//!   session never present a refresh token another one already rotated.
//!
//! Everything is hand-written over `reqwest`, the client's HTTP stack. The Rustdrive server and
//! every OAuth endpoint must use HTTPS unless they are on a loopback address (or on a host
//! listed in [`INSECURE_HTTP_HOSTS_ENV`], an explicit opt-in for test clients in a cluster).

mod device;
mod discovery;
mod error;
mod lock;
mod oidc;
mod session;
mod store;
mod tokens;

pub use device::{DeviceAuthorization, DevicePoll};
pub use discovery::{INSECURE_HTTP_HOSTS_ENV, ProviderMetadata, ServerAuth, discover_server};
pub use error::AuthError;
pub use oidc::OidcClient;
pub use session::{DEFAULT_SCOPE, LoginOptions, PendingLogin, TokenSource, logout, start_login};
pub use store::{
    FileTokenStore, KEYRING_SERVICE, Keychain, KeychainFirstStore, KeyringStore, OsKeychain,
    TokenStore, default_store, server_key,
};
pub use tokens::{Session, TokenSet};
