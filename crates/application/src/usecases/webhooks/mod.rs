//! Webhooks (phase 5): subscriptions to the change feed's events, delivered signed (Standard
//! Webhooks) through the egress guard.
//!
//! - [`manage`], [`deliveries`], [`replay`]: the REST API (decisions C7, C8, C11).
//! - [`dispatch`]: the `webhooks.dispatch` singleton that turns events into deliveries (C9).
//! - [`deliver`], [`sign`]: one delivery attempt per `webhook.deliver` job (C10).
//! - [`retention`]: the `webhooks.retention` singleton (C20).
//!
//! Module owners (streams.md section 1.1): W2-WEBHOOKS fills `manage`, `deliveries` and
//! `replay`; W2-DISPATCH fills `dispatch`, `deliver`, `sign` and `retention`. This file
//! belongs to W1-CORE.

pub mod deliver;
pub mod deliveries;
pub mod dispatch;
pub mod manage;
pub mod replay;
pub mod retention;
pub mod sign;

use std::time::Duration;

/// The `webhooks.*` settings the use cases need.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebhookSettings {
    /// Pause between dispatcher ticks once caught up (`webhooks.dispatch_interval_ms`).
    pub dispatch_interval: Duration,
    /// How long a subscription may keep failing before it is disabled
    /// (`webhooks.failure_window_hours`).
    pub failure_window: Duration,
}

impl Default for WebhookSettings {
    fn default() -> Self {
        Self {
            dispatch_interval: Duration::from_secs(1),
            failure_window: Duration::from_hours(24),
        }
    }
}

#[cfg(test)]
mod tests;
