//! The `HookRunner` callers use, and the hook jobs (phase 5).
//!
//! Placeholder (W1-CORE): [`AcceptAll`] whatever `hooks.endpoint` says, so every upload is
//! accepted and validation is 503. W2-HOOK-PIPELINE replaces [`hook_runner`] with the
//! `rustdrive-hooks-client` adapter when `hooks.endpoint` is set and writes the
//! `hook.post_commit` handler; W2-HOOK-ADMIN the `hooks.run_retention` singleton.

use std::sync::Arc;

use rustdrive_application::jobs::JobRegistry;
use rustdrive_application::ports::HookRunner;
use rustdrive_application::ports::hook_runner::AcceptAll;
use rustdrive_application::usecases::hooks::post_commit::PostCommitJob;
use rustdrive_application::usecases::hooks::retention::RunRetention;
use rustdrive_postgres::Database;

use crate::config::Config;
// Linked now so W2-HOOK-PIPELINE fills its crate without editing the binary's manifest.
use rustdrive_hooks_client as _;

/// Post-commit runs at once across the cluster.
pub const MAX_RUNNING_POST_COMMIT: u32 = 4;

pub fn hook_runner(_config: &Config) -> Arc<dyn HookRunner> {
    Arc::new(AcceptAll)
}

/// Registers `hook.post_commit` and `hooks.run_retention`.
pub fn register(
    registry: &mut JobRegistry,
    _config: &Config,
    _db: &Database,
) -> anyhow::Result<()> {
    registry.register(Arc::new(PostCommitJob), MAX_RUNNING_POST_COMMIT)?;
    registry.register_singleton(Arc::new(RunRetention))?;
    Ok(())
}
