//! `egress.*`: outbound HTTP for webhooks and hook `http-fetch` (decisions C5 and C22 of
//! phase 5). Every request goes through the egress guard; the two `allow_*` overrides are for
//! local development only.

use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct EgressConfig {
    pub timeout_seconds: u64,
    pub max_response_bytes: u64,
    /// Development only: allow targets that resolve to private, loopback or link-local
    /// addresses. Logged as a warning at startup.
    pub allow_private_targets: bool,
    /// Development only: allow `http://` targets. Logged as a warning at startup.
    pub allow_http: bool,
}

impl Default for EgressConfig {
    fn default() -> Self {
        Self {
            timeout_seconds: 10,
            max_response_bytes: 1024 * 1024,
            allow_private_targets: false,
            allow_http: false,
        }
    }
}

impl EgressConfig {
    /// The bounds checked at startup, as `(key, value, min, max)`.
    pub fn limits(&self) -> [(&'static str, u64, u64, u64); 2] {
        [
            ("egress.timeout_seconds", self.timeout_seconds, 1, 120),
            (
                "egress.max_response_bytes",
                self.max_response_bytes,
                1,
                64 * 1024 * 1024,
            ),
        ]
    }

    /// Whether a development override weakens the guard (warned at startup).
    pub fn is_relaxed(&self) -> bool {
        self.allow_private_targets || self.allow_http
    }
}
