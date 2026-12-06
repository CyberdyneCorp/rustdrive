//! The `hooks.run_retention` singleton (decision C20): deletes `hook_runs` rows older than
//! `hooks.run_retention_days`. W2-HOOK-ADMIN writes it.

use std::time::Duration;

use async_trait::async_trait;

use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::singleton_lock::SingletonGuard;

/// The `hooks.run_retention` singleton. Placeholder until W2-HOOK-ADMIN writes it: every tick does nothing.
#[derive(Debug, Default)]
pub struct RunRetention;

impl RunRetention {
    pub const NAME: &'static str = "hooks.run_retention";
}

#[async_trait]
impl SingletonTask for RunRetention {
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
