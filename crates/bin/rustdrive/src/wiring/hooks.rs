//! The `HookRunner` callers use, and the hook jobs (phase 5).
//!
//! With `hooks.endpoint` set, every caller (api, worker, s3, dav, mcp roles) runs hooks through
//! the `rustdrive-hooks-client` adapter: one connection to the hooks role per run, `http-fetch`
//! through the egress guard. Without it, [`NoHooksRole`]: validation is 503 and a bound
//! pre-commit hook fails closed (unless its binding fails open). The worker runs
//! `hook.post_commit` (W2-HOOK-PIPELINE) and the `hooks.run_retention` singleton
//! (W2-HOOK-ADMIN).

use std::sync::Arc;

use rustdrive_application::jobs::JobRegistry;
use rustdrive_application::ports::hook_runner::NoHooksRole;
use rustdrive_application::ports::{BlobStore, HookRunner};
use rustdrive_application::usecases::hooks::post_commit::PostCommitJob;
use rustdrive_application::usecases::hooks::retention::RunRetention;
use rustdrive_hooks_client::{ClientSettings, HooksClient};
use rustdrive_postgres::Database;
use rustdrive_postgres::catalog::CatalogDb;
use secrecy::ExposeSecret;

use crate::config::Config;

/// Post-commit runs at once across the cluster.
pub const MAX_RUNNING_POST_COMMIT: u32 = 4;

/// The hooks client when `hooks.endpoint` and `hooks.token` are set, else [`NoHooksRole`].
pub fn hook_runner(config: &Config) -> Arc<dyn HookRunner> {
    let hooks = &config.hooks;
    let (Some(endpoint), Some(token)) = (hooks.endpoint.as_deref(), hooks.token.as_ref()) else {
        return Arc::new(NoHooksRole);
    };
    rustdrive_hooks_client::metrics::describe();
    let settings = ClientSettings::new(endpoint, token.expose_secret());
    let egress = super::egress::egress_client(config);
    Arc::new(HooksClient::new(settings, egress))
}

/// Registers `hook.post_commit` and `hooks.run_retention`.
///
/// The post-commit handler runs use cases, so it gets its own `Services`, built like the
/// request roles' (`app_state`): the job registry is built before and apart from them, as
/// for every other handler here, which also build their own ports. On a node that is both
/// api and worker that is a second set of clients (blob store, KMS, Pyloros and its decision
/// cache, rate limiter); sharing one would mean threading `Services` through the registry.
pub fn register(
    registry: &mut JobRegistry,
    config: &Config,
    db: &Database,
    catalog: &CatalogDb,
) -> anyhow::Result<()> {
    let blobs: Arc<dyn BlobStore> = Arc::new(super::blob::blob_store(config)?);
    let services = super::services(config, db, catalog, blobs)?;
    registry.register(
        Arc::new(PostCommitJob::new(services)),
        MAX_RUNNING_POST_COMMIT,
    )?;
    registry.register_singleton(Arc::new(RunRetention::new(
        super::postgres::unit_of_work(db),
        Arc::new(rustdrive_application::ports::clock::SystemClock),
        config.app_settings().hooks.run_retention,
    )))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use secrecy::SecretString;

    use super::*;

    #[test]
    fn without_an_endpoint_no_hook_runs() {
        let runner = hook_runner(&Config::default());
        assert!(format!("{runner:?}").contains("NoHooksRole"));
    }

    #[test]
    fn with_an_endpoint_runs_go_to_the_hooks_role() {
        let mut config = Config::default();
        config.hooks.endpoint = Some("127.0.0.1:7070".into());
        config.hooks.token = Some(SecretString::from("t".repeat(32)));
        let runner = format!("{:?}", hook_runner(&config));
        assert!(runner.contains("HooksClient") && runner.contains("127.0.0.1:7070"));
        assert!(!runner.contains(&"t".repeat(32)), "the token stays hidden");
    }
}
