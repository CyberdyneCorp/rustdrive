//! The webhook jobs (phase 5): `webhooks.dispatch`, `webhook.deliver`, `webhook.replay` and
//! `webhooks.retention`.
//!
//! The delivery job sends through the egress guard ([`super::egress::egress_client`]) and
//! authorizes the subscription owner without a token: roles from Pyloros' role read (the
//! service client of `authz.pyloros.*`, cached 60 s; unreachable is a job retry, as without
//! a service client) and read access through the `AuthzPort` of `authz.backend`, asked at
//! every attempt without the API's decision cache, so a revoked grant stops deliveries at once.
//! W2-WEBHOOKS writes `webhook.replay`.

use std::sync::Arc;

use rustdrive_application::content::ContentKeys;
use rustdrive_application::credentials::CachedRoleDirectory;
use rustdrive_application::jobs::{Backoff, JobRegistry, KindOverrides};
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::usecases::webhooks::deliver::{
    DeliverJob, DeliveryPorts, infra_attempts,
};
use rustdrive_application::usecases::webhooks::dispatch::Dispatcher;
use rustdrive_application::usecases::webhooks::replay::ReplayJob;
use rustdrive_application::usecases::webhooks::retention::DeliveryRetention;
use rustdrive_postgres::Database;

use crate::config::Config;

/// Delivery attempts at once across the cluster.
pub const MAX_RUNNING_DELIVERIES: u32 = 16;

/// Registers `webhooks.dispatch`, `webhook.deliver`, `webhook.replay` and
/// `webhooks.retention`.
pub fn register(registry: &mut JobRegistry, config: &Config, db: &Database) -> anyhow::Result<()> {
    let uow = super::postgres::unit_of_work(db);
    let settings = config.webhooks.settings();
    registry.register_singleton(Arc::new(Dispatcher::new(
        uow.clone(),
        Arc::new(SystemClock),
        Arc::new(UuidV7Ids),
        settings.dispatch_interval,
    )))?;
    registry.register(
        Arc::new(DeliverJob::new(delivery_ports(config, db)?)),
        MAX_RUNNING_DELIVERIES,
    )?;
    // Infrastructure retries span the failure window (`jobs.kinds.webhook.deliver` still wins).
    let tries = infra_attempts(settings.failure_window, Backoff::default());
    registry.override_kind(
        DeliverJob::KIND,
        KindOverrides {
            max_attempts: Some(tries),
            ..KindOverrides::default()
        },
    )?;
    registry.register(
        Arc::new(ReplayJob::new(
            uow.clone(),
            Arc::new(UuidV7Ids),
            Arc::new(SystemClock),
        )),
        2,
    )?;
    registry.register_singleton(Arc::new(DeliveryRetention::new(
        uow,
        Arc::new(SystemClock),
        config.app_settings().event_retention,
    )))?;
    Ok(())
}

/// What the delivery job needs, built from the configuration.
fn delivery_ports(config: &Config, db: &Database) -> anyhow::Result<DeliveryPorts> {
    let uow = super::postgres::unit_of_work(db);
    let pyloros = &config.authz.pyloros;
    if pyloros.url.is_none() || pyloros.client_id.is_none() || pyloros.client_secret.is_none() {
        tracing::warn!(
            "authz.pyloros.url, client_id or client_secret is not set: webhook deliveries cannot \
             authorize their owners, so they are retried and then abandoned"
        );
    }
    let roles = super::credentials::role_directory(pyloros, uow.clone())?;
    Ok(DeliveryPorts {
        authz: super::authz::authz(db, uow.clone(), super::authz::rebac(config)?),
        keys: ContentKeys::new(super::kms::kms(config)),
        clock: Arc::new(SystemClock),
        ids: Arc::new(UuidV7Ids),
        egress: super::egress::egress_client(config),
        roles: Arc::new(CachedRoleDirectory::new(roles)),
        settings: config.webhooks.settings(),
        uow,
    })
}

#[cfg(test)]
mod tests {
    use rustdrive_postgres::DbSettings;

    use super::*;

    fn lazy_db() -> Database {
        Database::connect_lazy(&DbSettings {
            url: "postgres://127.0.0.1:1/unused".into(),
            max_connections: 1,
        })
        .unwrap()
    }

    #[tokio::test]
    async fn every_webhook_job_and_singleton_is_registered() {
        let mut config = Config::default();
        config.webhooks.dispatch_interval_ms = 250;
        let mut registry = JobRegistry::new();
        register(&mut registry, &config, &lazy_db()).unwrap();
        for kind in [DeliverJob::KIND, ReplayJob::KIND] {
            assert!(registry.handler(kind).is_some(), "{kind}");
        }
        let singletons: Vec<_> = registry
            .singletons()
            .iter()
            .map(|t| (t.name().to_owned(), t.interval()))
            .collect();
        let dispatch = singletons
            .iter()
            .find(|(name, _)| name == Dispatcher::NAME)
            .unwrap();
        assert_eq!(dispatch.1, std::time::Duration::from_millis(250));
        assert!(singletons.iter().any(|(n, _)| n == DeliveryRetention::NAME));
        let limit = registry
            .limits()
            .into_iter()
            .find(|l| l.kind == DeliverJob::KIND)
            .unwrap();
        assert_eq!(limit.max_running, MAX_RUNNING_DELIVERIES);
        // Ten-second doubling capped at an hour: about 24 h of infrastructure retries.
        assert_eq!(limit.max_attempts, 33);
    }
}
