//! `access_keys.*`: verifying S3 access keys and WebDAV app passwords (decisions C4, C5 and C18
//! of D-4a.6). Read by the credential authenticator (W2-CREDS).

use serde::{Deserialize, Serialize};

/// The longest `access_keys.cache_seconds` accepted: a revoked key is refused on every node at
/// once through the event bus, so the cache only bounds how stale a missed event can be.
pub const MAX_CACHE_SECONDS: u64 = 300;

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct AccessKeysConfig {
    /// How long a node keeps a verified credential; 0 to 300.
    pub cache_seconds: u64,
    /// Failed authentications per key ID and per client address in one window before `429`.
    pub failed_auth_per_window: u32,
    /// The failure window.
    pub failed_auth_window_seconds: u64,
}

impl Default for AccessKeysConfig {
    fn default() -> Self {
        Self {
            cache_seconds: 30,
            failed_auth_per_window: 10,
            failed_auth_window_seconds: 300,
        }
    }
}
