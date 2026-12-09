//! `arweave.*`: the Arweave gateway, bundler and installation wallet (phase 6, decisions C9
//! to C12, C20 and C26). Every request goes through the egress guard with an allowlist of
//! exactly the gateway and bundler hosts.

use std::path::PathBuf;
use std::time::Duration;

use rustdrive_application::publishing::ArweaveSettings;
use serde::{Deserialize, Serialize};

use super::mcp::is_http_url;

const GIB: u64 = 1024 * 1024 * 1024;

/// `arweave.mode`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArweaveMode {
    /// No Arweave: archives, anchoring and the Arweave site target answer 503 `unavailable`.
    #[default]
    Off,
    /// Items in one ANS-104 bundle posted as a layer-1 transaction to `arweave.gateway_url`
    /// (arlocal in development and CI).
    Direct,
    /// One streamed data item per `POST {bundler_url}/tx` (Turbo-compatible; production).
    Bundler,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ArweaveConfig {
    pub mode: ArweaveMode,
    /// Prices, statuses, item fetches and GraphQL (`https://arweave.net`).
    pub gateway_url: Option<String>,
    pub bundler_url: Option<String>,
    /// The installation wallet (an Arweave JWK), read only by the worker role, never logged.
    pub wallet_file: Option<PathBuf>,
    /// The wallet's address: the owner anchors are found by on API nodes, checked against
    /// `arweave.wallet_file` by the worker.
    pub wallet_address: Option<String>,
    /// Confirmations after which an upload counts as confirmed.
    pub confirmations: u32,
    /// An upload not confirmed this long after submission fails and is refunded.
    pub confirm_window_hours: u64,
    pub poll_interval_seconds: u64,
    /// Added to the gateway's price for the estimate charged to tenant credits.
    pub price_margin_percent: u32,
    /// Largest archive; a larger file is 413 at the estimate.
    pub max_item_bytes: u64,
}

impl Default for ArweaveConfig {
    fn default() -> Self {
        Self {
            mode: ArweaveMode::Off,
            gateway_url: None,
            bundler_url: None,
            wallet_file: None,
            wallet_address: None,
            confirmations: 10,
            confirm_window_hours: 48,
            poll_interval_seconds: 60,
            price_margin_percent: 10,
            max_item_bytes: GIB,
        }
    }
}

impl ArweaveConfig {
    /// The pricing and confirmation settings the archive use cases and jobs take.
    pub fn settings(&self) -> ArweaveSettings {
        ArweaveSettings {
            price_margin_percent: self.price_margin_percent,
            max_item_bytes: self.max_item_bytes,
            confirmations: self.confirmations,
            confirm_window: Duration::from_hours(self.confirm_window_hours),
            poll_interval: Duration::from_secs(self.poll_interval_seconds),
        }
    }

    /// The settings the roles need for the configured mode: every role that talks to Arweave
    /// needs the gateway, the bundler transport its bundler, workers the wallet, and API nodes
    /// its address for anchor verification.
    pub fn missing(&self, api: bool, worker: bool) -> Vec<&'static str> {
        let on = self.mode != ArweaveMode::Off && (api || worker);
        let bundler = self.mode == ArweaveMode::Bundler && worker;
        [
            ("arweave.gateway_url", on && self.gateway_url.is_none()),
            ("arweave.bundler_url", bundler && self.bundler_url.is_none()),
            (
                "arweave.wallet_file",
                on && worker && self.wallet_file.is_none(),
            ),
            (
                "arweave.wallet_address",
                on && api && self.wallet_address.is_none(),
            ),
        ]
        .into_iter()
        .filter_map(|(key, absent)| absent.then_some(key))
        .collect()
    }

    /// The first URL setting that is not an `http://` or `https://` URL.
    pub fn invalid_url(&self) -> Option<&'static str> {
        [
            ("arweave.gateway_url", &self.gateway_url),
            ("arweave.bundler_url", &self.bundler_url),
        ]
        .into_iter()
        .find(|(_, url)| url.as_deref().is_some_and(|u| !is_http_url(u)))
        .map(|(key, _)| key)
    }

    /// The bounds checked at startup, as `(key, value, min, max)`.
    pub fn limits(&self) -> [(&'static str, u64, u64, u64); 5] {
        [
            ("arweave.confirmations", self.confirmations.into(), 1, 1000),
            (
                "arweave.confirm_window_hours",
                self.confirm_window_hours,
                1,
                24 * 30,
            ),
            (
                "arweave.poll_interval_seconds",
                self.poll_interval_seconds,
                1,
                3600,
            ),
            (
                "arweave.price_margin_percent",
                self.price_margin_percent.into(),
                0,
                1000,
            ),
            ("arweave.max_item_bytes", self.max_item_bytes, 1, 10 * GIB),
        ]
    }
}
