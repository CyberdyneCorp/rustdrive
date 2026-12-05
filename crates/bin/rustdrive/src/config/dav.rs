//! `dav.*`: the WebDAV endpoint (`--role dav`, decisions C13 and C18 of D-4a.6).

use std::net::SocketAddr;

use serde::{Deserialize, Serialize};

/// The longest `dav.max_lock_seconds` accepted: one day.
pub const MAX_LOCK_SECONDS: u64 = 24 * 60 * 60;

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct DavConfig {
    /// Address the dav role listens on.
    pub listen: SocketAddr,
    /// Accept Basic authentication over plain HTTP. Development only: the node logs a warning
    /// at startup.
    pub allow_insecure_http: bool,
    /// The longest lock a client may take or refresh to; 1 to 86400.
    pub max_lock_seconds: u64,
}

impl Default for DavConfig {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([0, 0, 0, 0], 8082)),
            allow_insecure_http: false,
            max_lock_seconds: 3600,
        }
    }
}

impl DavConfig {
    pub fn gateway_settings(&self) -> rustdrive_webdav::DavSettings {
        rustdrive_webdav::DavSettings {
            allow_insecure_http: self.allow_insecure_http,
            max_lock_seconds: self.max_lock_seconds,
        }
    }
}
