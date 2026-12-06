//! `GET /v1/changes/watch` (decisions C3, C4 of phase 5): the node's one event-bus
//! subscription fanned out to its server-sent-event streams, and the per-principal stream cap.
//!
//! W1-CORE: the type the HTTP layer reaches through `rustdrive_http::watch::layer` and its
//! settings. W2-SSE writes the fan-out, the stream reads (through
//! [`list_changes`](super::list_changes) with `kinds`) and the cap.

use std::sync::Arc;
use std::time::Duration;

use crate::ports::EventBus;

/// The `changes.watch_*` settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WatchSettings {
    /// A `:` comment after this long without a message (`changes.watch_keepalive_seconds`).
    pub keepalive: Duration,
    /// Open streams per `(tenant, subject)` on one node
    /// (`changes.watch_max_streams_per_principal`).
    pub max_streams_per_principal: u32,
    /// A stream closes after this long; the client reconnects (`changes.watch_max_seconds`).
    pub max_duration: Duration,
}

impl Default for WatchSettings {
    fn default() -> Self {
        Self {
            keepalive: Duration::from_secs(20),
            max_streams_per_principal: 10,
            max_duration: Duration::from_mins(15),
        }
    }
}

/// The node's watch streams: one per process, shared by every request.
#[derive(Debug, Clone)]
pub struct WatchHub {
    bus: Arc<dyn EventBus>,
    settings: WatchSettings,
}

impl WatchHub {
    pub fn new(bus: Arc<dyn EventBus>, settings: WatchSettings) -> Self {
        Self { bus, settings }
    }

    /// The bus the hub subscribes to.
    pub fn bus(&self) -> &Arc<dyn EventBus> {
        &self.bus
    }

    pub fn settings(&self) -> WatchSettings {
        self.settings
    }
}
