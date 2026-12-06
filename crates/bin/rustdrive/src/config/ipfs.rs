//! `ipfs.*`: how workers reach IPFS (phase 6, decisions C7, C9 and C26). The Kubo RPC and the
//! IPFS Cluster REST API are operator infrastructure on a private network, reached outside the
//! egress guard, so their URLs come only from here.

use std::path::PathBuf;

use secrecy::SecretString;
use serde::{Deserialize, Serialize};

use super::mcp::is_http_url;
use super::redacted;

/// `ipfs.mode`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IpfsMode {
    /// No IPFS: the pin routes and the IPFS site target answer 503 `unavailable`.
    #[default]
    Off,
    /// One Kubo per worker at `ipfs.rpc_url`; refused when more than one worker runs.
    Sidecar,
    /// IPFS Cluster at `ipfs.cluster_url` for adds and pins, IPNS through `ipfs.rpc_url`.
    Cluster,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct IpfsConfig {
    pub mode: IpfsMode,
    /// The Kubo RPC (`http://kubo:5001`): admin-level, never public.
    pub rpc_url: Option<String>,
    /// The IPFS Cluster REST API (`http://cluster:9094`).
    pub cluster_url: Option<String>,
    /// Basic-auth or bearer credential of the Cluster REST API (secret).
    #[serde(serialize_with = "redacted")]
    pub cluster_token: Option<SecretString>,
    pub cluster_token_file: Option<PathBuf>,
    /// Deadline of one RPC call; adds stream large bodies.
    pub timeout_seconds: u64,
    /// Lifetime of the IPNS records published for IPFS sites.
    pub ipns_lifetime_hours: u64,
}

impl Default for IpfsConfig {
    fn default() -> Self {
        Self {
            mode: IpfsMode::Off,
            rpc_url: None,
            cluster_url: None,
            cluster_token: None,
            cluster_token_file: None,
            timeout_seconds: 300,
            ipns_lifetime_hours: 48,
        }
    }
}

impl IpfsConfig {
    /// The settings a worker needs for the configured mode.
    pub fn missing(&self, worker: bool) -> Vec<&'static str> {
        let (needs_rpc, needs_cluster) = match self.mode {
            IpfsMode::Off => (false, false),
            IpfsMode::Sidecar => (true, false),
            IpfsMode::Cluster => (true, true),
        };
        [
            (
                "ipfs.rpc_url",
                worker && needs_rpc && self.rpc_url.is_none(),
            ),
            (
                "ipfs.cluster_url",
                worker && needs_cluster && self.cluster_url.is_none(),
            ),
        ]
        .into_iter()
        .filter_map(|(key, absent)| absent.then_some(key))
        .collect()
    }

    /// The first URL setting that is not an `http://` or `https://` URL.
    pub fn invalid_url(&self) -> Option<&'static str> {
        [
            ("ipfs.rpc_url", &self.rpc_url),
            ("ipfs.cluster_url", &self.cluster_url),
        ]
        .into_iter()
        .find(|(_, url)| url.as_deref().is_some_and(|u| !is_http_url(u)))
        .map(|(key, _)| key)
    }

    /// The bounds checked at startup, as `(key, value, min, max)`.
    pub fn limits(&self) -> [(&'static str, u64, u64, u64); 2] {
        [
            ("ipfs.timeout_seconds", self.timeout_seconds, 1, 3600),
            ("ipfs.ipns_lifetime_hours", self.ipns_lifetime_hours, 1, 720),
        ]
    }
}
