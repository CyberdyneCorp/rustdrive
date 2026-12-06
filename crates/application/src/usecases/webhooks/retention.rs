//! The `webhooks.retention` singleton (decision C20): deletes deliveries and attempts older
//! than `changes.retention_days`. W2-DISPATCH writes it.

use std::time::Duration;

use async_trait::async_trait;

use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::singleton_lock::SingletonGuard;

/// The `webhooks.retention` singleton. Placeholder until W2-DISPATCH writes it: every tick does nothing.
#[derive(Debug, Default)]
pub struct DeliveryRetention;

impl DeliveryRetention {
    pub const NAME: &'static str = "webhooks.retention";
}

#[async_trait]
impl SingletonTask for DeliveryRetention {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn interval(&self) -> Duration {
        Duration::from_hours(1)
    }

    async fn tick(&self, _guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        Ok(())
    }
}
