//! Upload hooks (phase 5): tenant WebAssembly components run before and after an upload's
//! commit, through the [`HookRunner`](crate::ports::HookRunner) port.
//!
//! - [`pre_commit`]: called by every upload path before its commit transaction (decision C17).
//! - [`post_commit`]: the `hook.post_commit` job, enqueued by the commit (C18).
//! - [`content`], [`host`], [`apply`]: what a run reads and what its writes become.
//! - [`components`], [`bindings`], [`runs`], [`test_run`], [`retention`]: the admin API (C19,
//!   C20).
//!
//! Module owners (streams.md section 1.1): W2-HOOK-PIPELINE fills `pre_commit`, `post_commit`,
//! `host`, `content` and `apply`; W2-HOOK-ADMIN fills `components`, `bindings`, `runs`,
//! `test_run` and `retention`. This file belongs to W1-CORE.

pub mod apply;
pub mod bindings;
pub mod components;
pub mod content;
pub mod host;
pub mod post_commit;
pub mod pre_commit;
pub mod retention;
pub mod runs;
pub mod test_run;

use std::time::Duration;

use rustdrive_domain::HookTrigger;

use crate::ports::HookLimits;

/// The `hooks.*` settings the use cases need.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HookSettings {
    /// Fuel per run (`hooks.fuel_per_run`).
    pub fuel_per_run: u64,
    /// Linear memory cap per run (`hooks.memory_bytes`).
    pub memory_bytes: u64,
    /// Wall-clock budget of a pre-commit run (`hooks.pre_commit_budget_ms`).
    pub pre_commit_budget: Duration,
    /// Wall-clock budget of a post-commit or test run (`hooks.post_commit_budget_ms`).
    pub post_commit_budget: Duration,
    /// Most decrypted bytes a run reads (`hooks.max_read_bytes`).
    pub max_read_bytes: u64,
    /// Largest component accepted by `POST /v1/hooks` (`hooks.max_component_bytes`).
    pub max_component_bytes: u64,
    /// How long `hook_runs` rows are kept (`hooks.run_retention_days`).
    pub run_retention: Duration,
}

impl HookSettings {
    /// The limits of a run of `trigger`.
    pub fn limits(&self, trigger: HookTrigger) -> HookLimits {
        let budget = match trigger {
            HookTrigger::PreCommit => self.pre_commit_budget,
            HookTrigger::PostCommit | HookTrigger::Test => self.post_commit_budget,
        };
        HookLimits {
            fuel: self.fuel_per_run,
            memory_bytes: self.memory_bytes,
            budget,
            max_read_bytes: self.max_read_bytes,
        }
    }
}

impl Default for HookSettings {
    fn default() -> Self {
        const MIB: u64 = 1024 * 1024;
        Self {
            fuel_per_run: 5_000_000_000,
            memory_bytes: 64 * MIB,
            pre_commit_budget: Duration::from_secs(2),
            post_commit_budget: Duration::from_secs(30),
            max_read_bytes: 16 * MIB,
            max_component_bytes: 16 * MIB,
            run_retention: Duration::from_hours(30 * 24),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
