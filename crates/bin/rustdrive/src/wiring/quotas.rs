//! Quotas on the worker (change `quotas-usage-metering`, group 3): the `quotas.plan_sync`
//! and `usage.reconcile` singletons and the `quotas.plan_sync_tenant` job, with the plan
//! source `quotas.plan_source` names and their metrics at zero.
//!
//! `operator` (the default) reads the plans recorded with `rustdrive admin quota plan`;
//! `pyloros` reads Pyloros' entitlement listing with the `authz.pyloros` service client, which
//! Pyloros v0.1.0 refuses (every sync records `unauthorized` and keeps the cached plan).

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use rustdrive_application::jobs::JobRegistry;
use rustdrive_application::ports::EntitlementDirectory;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::quota::{
    OperatorPlans, PlanSync, PlanSyncJob, ReconcileSettings, SyncSettings, UsageReconcile, metrics,
};
use rustdrive_auth_pyloros::{PylorosEntitlementDirectory, PylorosEntitlementsConfig};
use rustdrive_postgres::{Database, PgUsageReconcileReader};

use crate::config::{Config, PlanSource, QuotasConfig, UsageConfig};

/// Queued `quotas.plan_sync_tenant` jobs run at most this many at a time per cluster: each is
/// one directory lookup.
const MAX_RUNNING_SYNCS: u32 = 4;

/// Registers the plan sync (singleton and job) and the reconcile.
pub fn register(registry: &mut JobRegistry, config: &Config, db: &Database) -> anyhow::Result<()> {
    let uow = super::postgres::unit_of_work(db);
    let quotas = config.quotas.settings();
    let sync = Arc::new(PlanSync::new(
        uow.clone(),
        directory(config, db)?,
        Arc::new(SystemClock),
        quotas.clone(),
        sync_settings(&config.quotas),
    ));
    let reconcile = UsageReconcile::new(
        uow,
        Arc::new(PgUsageReconcileReader::new(db)),
        Arc::new(SystemClock),
        quotas.levels,
        reconcile_settings(&config.usage),
    );
    metrics::register_worker_metrics();
    registry.register_singleton(sync.clone())?;
    registry.register(Arc::new(PlanSyncJob::new(sync)), MAX_RUNNING_SYNCS)?;
    registry.register_singleton(Arc::new(reconcile))?;
    Ok(())
}

/// The plan source `quotas.plan_source` names.
fn directory(config: &Config, db: &Database) -> anyhow::Result<Arc<dyn EntitlementDirectory>> {
    if config.quotas.plan_source == PlanSource::Operator {
        return Ok(Arc::new(OperatorPlans::new(super::postgres::unit_of_work(
            db,
        ))));
    }
    let pyloros = &config.authz.pyloros;
    let (Some(url), Some(client_id), Some(secret)) = (
        pyloros.url.as_deref(),
        pyloros.client_id.as_deref(),
        pyloros.client_secret.clone(),
    ) else {
        anyhow::bail!(
            "quotas.plan_source = \"pyloros\" needs authz.pyloros.url, client_id and \
             client_secret (the service client that reads entitlements)"
        );
    };
    tracing::warn!(
        "quotas.plan_source = \"pyloros\": Pyloros v0.1.0 refuses a service client on its \
         entitlement listing, so every plan sync keeps the cached plan until Pyloros allows it"
    );
    let adapter = PylorosEntitlementsConfig::new(url, client_id, secret);
    let directory =
        PylorosEntitlementDirectory::new(adapter).context("building the entitlement client")?;
    Ok(Arc::new(directory))
}

/// The sync's pace from `quotas.*` (bounds checked at startup).
fn sync_settings(quotas: &QuotasConfig) -> SyncSettings {
    SyncSettings {
        product_key: quotas.product_key.clone(),
        interval: Duration::from_secs(quotas.sync_interval_seconds),
        concurrency: usize::try_from(quotas.sync_concurrency).unwrap_or(1),
        timeout: Duration::from_millis(quotas.sync_timeout_ms),
        stale_after: Duration::from_secs(quotas.sync_stale_alert_seconds),
    }
}

/// The reconcile's pace from `usage.*` (bounds checked at startup).
pub(crate) fn reconcile_settings(usage: &UsageConfig) -> ReconcileSettings {
    ReconcileSettings {
        interval: Duration::from_secs(usage.reconcile_interval_seconds),
        timeout: Duration::from_secs(usage.reconcile_timeout_seconds),
        retention_days: u16::try_from(usage.snapshot_retention_days).unwrap_or(u16::MAX),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_follow_the_configuration_defaults() {
        assert_eq!(
            sync_settings(&QuotasConfig::default()),
            SyncSettings::default()
        );
        assert_eq!(
            reconcile_settings(&UsageConfig::default()),
            ReconcileSettings::default()
        );
    }

    #[tokio::test]
    async fn the_pyloros_source_needs_the_service_client() {
        let db = Database::connect_lazy(&rustdrive_postgres::DbSettings {
            url: "postgres://127.0.0.1:1/unused".into(),
            max_connections: 1,
        })
        .unwrap();
        let mut config = Config::default();
        assert_eq!(
            directory(&config, &db).unwrap().source(),
            rustdrive_domain::PlanStatus::Operator
        );
        config.quotas.plan_source = PlanSource::Pyloros;
        let err = directory(&config, &db).unwrap_err().to_string();
        assert!(err.contains("authz.pyloros"), "{err}");
        config.authz.pyloros.url = Some("http://127.0.0.1:9".into());
        config.authz.pyloros.client_id = Some("rustdrive".into());
        config.authz.pyloros.client_secret = Some("test".to_owned().into());
        assert_eq!(
            directory(&config, &db).unwrap().source(),
            rustdrive_domain::PlanStatus::Entitled
        );
    }
}
