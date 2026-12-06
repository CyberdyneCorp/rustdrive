//! `hooks.*`: the `hooks` role (the WebAssembly sandbox) and how callers reach it (decisions
//! C14, C15 and C22 of phase 5).

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use rustdrive_application::usecases::hooks::HookSettings;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};

use super::{ConfigError, redacted};

const MIB: u64 = 1024 * 1024;

/// The shortest `hooks.token` accepted, in bytes: the token is the listener's only guard.
pub const MIN_TOKEN_BYTES: usize = 32;

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct HooksConfig {
    /// Address the hooks role listens on. Keep it private: the token is its only guard.
    pub listen: SocketAddr,
    /// Where callers (api, worker, s3, dav, mcp roles) reach the hooks role, `host:port`;
    /// unset runs no hook (`POST /v1/hooks` is 503 and a bound pre-commit hook fails closed).
    pub endpoint: Option<String>,
    /// Shared by the hooks role and its callers; at least [`MIN_TOKEN_BYTES`] long. A blank
    /// value counts as unset.
    #[serde(serialize_with = "redacted")]
    pub token: Option<SecretString>,
    pub token_file: Option<PathBuf>,
    pub fuel_per_run: u64,
    pub memory_bytes: u64,
    pub pre_commit_budget_ms: u64,
    pub post_commit_budget_ms: u64,
    pub max_read_bytes: u64,
    pub max_component_bytes: u64,
    pub compiled_cache_entries: u32,
    pub run_retention_days: u64,
}

impl Default for HooksConfig {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([127, 0, 0, 1], 7070)),
            endpoint: None,
            token: None,
            token_file: None,
            fuel_per_run: 5_000_000_000,
            memory_bytes: 64 * MIB,
            pre_commit_budget_ms: 2000,
            post_commit_budget_ms: 30_000,
            max_read_bytes: 16 * MIB,
            max_component_bytes: 16 * MIB,
            compiled_cache_entries: 64,
            run_retention_days: 30,
        }
    }
}

impl HooksConfig {
    /// The token without surrounding whitespace, unless it is unset or blank.
    fn given_token(&self) -> Option<&str> {
        let token = self.token.as_ref()?.expose_secret().trim();
        (!token.is_empty()).then_some(token)
    }

    /// Whether a non-blank token is set.
    pub fn has_token(&self) -> bool {
        self.given_token().is_some()
    }

    /// Refuses a set token shorter than [`MIN_TOKEN_BYTES`].
    pub fn ensure_token_strong(&self) -> Result<(), ConfigError> {
        match self.given_token() {
            Some(token) if token.len() < MIN_TOKEN_BYTES => Err(ConfigError::Invalid(format!(
                "hooks.token must be at least {MIN_TOKEN_BYTES} bytes"
            ))),
            _ => Ok(()),
        }
    }

    /// The use-case view of these settings.
    pub fn settings(&self) -> HookSettings {
        HookSettings {
            fuel_per_run: self.fuel_per_run,
            memory_bytes: self.memory_bytes,
            pre_commit_budget: Duration::from_millis(self.pre_commit_budget_ms),
            post_commit_budget: Duration::from_millis(self.post_commit_budget_ms),
            max_read_bytes: self.max_read_bytes,
            max_component_bytes: self.max_component_bytes,
            run_retention: Duration::from_hours(self.run_retention_days.saturating_mul(24)),
        }
    }

    /// The bounds checked at startup, as `(key, value, min, max)`.
    pub fn limits(&self) -> [(&'static str, u64, u64, u64); 7] {
        [
            ("hooks.fuel_per_run", self.fuel_per_run, 1, u64::MAX),
            ("hooks.memory_bytes", self.memory_bytes, MIB, 4096 * MIB),
            (
                "hooks.pre_commit_budget_ms",
                self.pre_commit_budget_ms,
                1,
                60_000,
            ),
            (
                "hooks.post_commit_budget_ms",
                self.post_commit_budget_ms,
                1,
                600_000,
            ),
            ("hooks.max_read_bytes", self.max_read_bytes, 0, u64::MAX),
            (
                "hooks.max_component_bytes",
                self.max_component_bytes,
                1,
                256 * MIB,
            ),
            ("hooks.run_retention_days", self.run_retention_days, 1, 3650),
        ]
    }
}
