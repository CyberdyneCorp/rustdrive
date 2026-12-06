//! `webhooks.*`: the dispatcher's pace and the failure window (decisions C9, C10 and C22 of
//! phase 5).

use std::time::Duration;

use rustdrive_application::usecases::webhooks::WebhookSettings;
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct WebhooksConfig {
    pub dispatch_interval_ms: u64,
    pub failure_window_hours: u64,
}

impl Default for WebhooksConfig {
    fn default() -> Self {
        Self {
            dispatch_interval_ms: 1000,
            failure_window_hours: 24,
        }
    }
}

impl WebhooksConfig {
    /// The use-case view of these settings.
    pub fn settings(&self) -> WebhookSettings {
        WebhookSettings {
            dispatch_interval: Duration::from_millis(self.dispatch_interval_ms),
            failure_window: Duration::from_hours(self.failure_window_hours),
        }
    }

    /// The bounds checked at startup, as `(key, value, min, max)`.
    pub fn limits(&self) -> [(&'static str, u64, u64, u64); 2] {
        [
            (
                "webhooks.dispatch_interval_ms",
                self.dispatch_interval_ms,
                10,
                60_000,
            ),
            (
                "webhooks.failure_window_hours",
                self.failure_window_hours,
                1,
                24 * 30,
            ),
        ]
    }
}
