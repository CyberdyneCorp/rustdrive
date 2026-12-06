//! The `webhooks.dispatch` singleton (decision C9): matches committed events to active
//! subscriptions and inserts their deliveries, one transaction per batch. W2-DISPATCH writes it.

use std::time::Duration;

use async_trait::async_trait;

use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::singleton_lock::SingletonGuard;

/// The `webhooks.dispatch` singleton. Placeholder until W2-DISPATCH writes it: every tick does nothing.
#[derive(Debug, Default)]
pub struct Dispatcher;

impl Dispatcher {
    pub const NAME: &'static str = "webhooks.dispatch";
}

#[async_trait]
impl SingletonTask for Dispatcher {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn interval(&self) -> Duration {
        Duration::from_secs(1)
    }

    async fn tick(&self, _guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        Ok(())
    }
}
