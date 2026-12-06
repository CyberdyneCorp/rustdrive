//! `publishing.*`: the two-step confirmation of Arweave archives and site publishes (phase 6,
//! decisions C8 and C26).

use std::time::Duration;

use rustdrive_application::confirmations::Confirmations;
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PublishingConfig {
    /// How long a preview's confirmation token stays valid.
    pub confirmation_ttl_seconds: u64,
}

impl Default for PublishingConfig {
    fn default() -> Self {
        Self {
            confirmation_ttl_seconds: Confirmations::DEFAULT_TTL.as_secs(),
        }
    }
}

impl PublishingConfig {
    pub fn confirmations(&self) -> Confirmations {
        Confirmations::new(Duration::from_secs(self.confirmation_ttl_seconds))
    }

    /// The bounds checked at startup, as `(key, value, min, max)`.
    pub fn limits(&self) -> [(&'static str, u64, u64, u64); 1] {
        [(
            "publishing.confirmation_ttl_seconds",
            self.confirmation_ttl_seconds,
            60,
            3600,
        )]
    }
}
