//! The webhook jobs (phase 5).
//!
//! Placeholder (W1-CORE): the handlers and singletons do nothing yet. W2-DISPATCH writes
//! `webhooks.dispatch`, `webhook.deliver` and `webhooks.retention`; W2-WEBHOOKS
//! `webhook.replay`.

use std::sync::Arc;

use rustdrive_application::jobs::JobRegistry;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::usecases::webhooks::deliver::DeliverJob;
use rustdrive_application::usecases::webhooks::dispatch::Dispatcher;
use rustdrive_application::usecases::webhooks::replay::ReplayJob;
use rustdrive_application::usecases::webhooks::retention::DeliveryRetention;
use rustdrive_postgres::Database;

use crate::config::Config;

/// Delivery attempts at once across the cluster.
pub const MAX_RUNNING_DELIVERIES: u32 = 16;

/// Registers `webhooks.dispatch`, `webhook.deliver`, `webhook.replay` and
/// `webhooks.retention`.
pub fn register(registry: &mut JobRegistry, _config: &Config, db: &Database) -> anyhow::Result<()> {
    registry.register_singleton(Arc::new(Dispatcher))?;
    registry.register(Arc::new(DeliverJob), MAX_RUNNING_DELIVERIES)?;
    registry.register(
        Arc::new(ReplayJob::new(
            super::postgres::unit_of_work(db),
            Arc::new(UuidV7Ids),
            Arc::new(SystemClock),
        )),
        2,
    )?;
    registry.register_singleton(Arc::new(DeliveryRetention))?;
    Ok(())
}
