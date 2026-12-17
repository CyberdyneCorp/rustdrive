//! Whether a background job may delete for good (retention R17 and R18): the trash purge,
//! version pruning and blob GC ask before each pass, and the first two before each page.
//!
//! They may not while the operator has paused automatic deletion (`retention.paused`, for the
//! first start of a restored database), and while a clock cannot be trusted. A clock set forward
//! would end periods, and the grace after a hold is lifted, too early. So the database's clock
//! must agree with the worker's within `retention.max_clock_skew_seconds`, and must not be
//! behind a time it already showed: the latest time seen while the clocks agreed is remembered,
//! and nothing is deleted until the database's clock has passed it again. The memory is the
//! process's, so restarting the worker clears it.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rustdrive_domain::Timestamp;
use rustdrive_domain::shard::ShardId;
use tokio::time::Instant;

use super::{RetentionSettings, metrics};
use crate::error::AppError;
use crate::ports::Clock;
use crate::uow::UnitOfWork;

/// The shortest time between two scrapes that query the database.
const REFRESH: Duration = Duration::from_secs(15);

/// Why automatic deletion does not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stopped {
    /// `retention.paused`.
    Paused,
    /// The database's clock is too far from the worker's.
    ClockSkew,
    /// The database's clock is behind a time it already showed.
    ClockWentBack,
}

impl Stopped {
    pub const fn as_str(self) -> &'static str {
        match self {
            Stopped::Paused => "paused",
            Stopped::ClockSkew => "clock_skew",
            Stopped::ClockWentBack => "clock_went_back",
        }
    }
}

/// One shard's switch of automatic deletion, shared by its jobs and its metrics.
#[derive(Debug)]
pub struct AutomaticDeletion {
    uow: Arc<dyn UnitOfWork>,
    clock: Arc<dyn Clock>,
    settings: RetentionSettings,
    shard: ShardId,
    /// The latest database time seen while the clocks agreed. Held while the clock is read, so
    /// two checks cannot see each other's readings in the wrong order.
    latest: tokio::sync::Mutex<Option<Timestamp>>,
    refreshed: Mutex<Option<Instant>>,
}

impl AutomaticDeletion {
    pub fn new(
        uow: Arc<dyn UnitOfWork>,
        clock: Arc<dyn Clock>,
        settings: RetentionSettings,
        shard: ShardId,
    ) -> Self {
        Self {
            uow,
            clock,
            settings,
            shard,
            latest: tokio::sync::Mutex::new(None),
            refreshed: Mutex::new(None),
        }
    }

    /// Reads the clocks and says why nothing may be deleted now; `None` when it may.
    pub async fn stopped(&self) -> Result<Option<Stopped>, AppError> {
        let clock = self.check_clock().await?;
        metrics::set_paused(&self.shard, self.settings.paused);
        Ok(if self.settings.paused {
            Some(Stopped::Paused)
        } else {
            clock
        })
    }

    /// Whether `task` may delete now; logs why when it may not.
    pub async fn allows(&self, task: &'static str) -> Result<bool, AppError> {
        let stopped = self.stopped().await?;
        if let Some(why) = stopped {
            let (shard, reason) = (self.shard.as_str(), why.as_str());
            tracing::warn!(task, shard, reason, "automatic deletion is stopped");
        }
        Ok(stopped.is_none())
    }

    async fn check_clock(&self) -> Result<Option<Stopped>, AppError> {
        let mut latest = self.latest.lock().await;
        let database = {
            let mut tx = self.uow.begin().await?;
            tx.retention_due().database_time().await?
        };
        let skew = (database - self.clock.now()).abs();
        let back = latest.map_or(time::Duration::ZERO, |seen| seen - database);
        metrics::set_clock_skew(&self.shard, skew.max(back).as_seconds_f64());
        if skew > self.settings.max_clock_skew {
            return Ok(Some(Stopped::ClockSkew));
        }
        if back.is_positive() {
            return Ok(Some(Stopped::ClockWentBack));
        }
        *latest = Some(database);
        Ok(None)
    }

    /// Sets the shard's gauges for a scrape, at most every 15 seconds.
    pub async fn refresh_metrics(&self) -> Result<(), AppError> {
        if !self.refresh_due() {
            return Ok(());
        }
        let holds = {
            let mut tx = self.uow.begin().await?;
            tx.retention_due().active_holds().await?
        };
        metrics::set_active_holds(&self.shard, holds);
        self.stopped().await.map(drop)
    }

    /// Claims the next refresh: concurrent scrapes query once.
    fn refresh_due(&self) -> bool {
        let now = Instant::now();
        let mut last = self
            .refreshed
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if last.is_some_and(|at| now < at + REFRESH) {
            return false;
        }
        *last = Some(now);
        true
    }
}

/// Whether `task` may delete; a job without a switch (a test's) always may.
pub(crate) async fn allows(
    switch: Option<&Arc<AutomaticDeletion>>,
    task: &'static str,
) -> Result<bool, AppError> {
    match switch {
        Some(switch) => switch.allows(task).await,
        None => Ok(true),
    }
}

#[cfg(test)]
mod tests {
    use time::Duration as Span;

    use super::*;
    use crate::fakes::FakeWorld;
    use crate::metrics::testing::recorded;
    use crate::retention::testing::{set_database_ahead, switch};

    const SHARD: [(&str, &str); 1] = [("shard", "s0")];

    #[tokio::test]
    async fn the_clocks_must_agree_within_the_limit() {
        let world = FakeWorld::new();
        let switch = switch(&world, RetentionSettings::default());
        for (ahead, stopped, skew) in [
            (Span::ZERO, None, 0.0),
            (Span::seconds(-300), None, 300.0),
            (Span::seconds(300), None, 300.0),
            (Span::seconds(301), Some(Stopped::ClockSkew), 301.0),
            (Span::days(365), Some(Stopped::ClockSkew), 365.0 * 86_400.0),
            (Span::hours(-1), Some(Stopped::ClockSkew), 3600.0),
        ] {
            *switch.latest.lock().await = None;
            set_database_ahead(&world, ahead).await;
            let (got, metrics) = recorded(switch.stopped()).await;
            assert_eq!(got.unwrap(), stopped, "{ahead}");
            assert_eq!(metrics.value(metrics::CLOCK_SKEW, &SHARD), Some(skew));
        }
    }

    /// Both clocks of one host step back together: they still agree, and only the memory shows
    /// it. Deleting starts again once the database's clock passes where it was.
    #[tokio::test]
    async fn a_database_clock_that_went_back_stops_until_it_catches_up() {
        let world = FakeWorld::new();
        let switch = switch(&world, RetentionSettings::default());
        assert_eq!(switch.stopped().await.unwrap(), None);
        let seen = world.clock.now();
        world.clock.set(seen - Span::hours(2));

        for _ in 0..2 {
            let (got, metrics) = recorded(switch.stopped()).await;
            assert_eq!(got.unwrap(), Some(Stopped::ClockWentBack));
            assert_eq!(metrics.value(metrics::CLOCK_SKEW, &SHARD), Some(7200.0));
        }
        world.clock.set(seen + Span::seconds(1));
        assert_eq!(switch.stopped().await.unwrap(), None);
    }

    /// A wrong time is not remembered: once the clock is corrected, deleting goes on.
    #[tokio::test]
    async fn a_corrected_skew_is_not_a_clock_that_went_back() {
        let world = FakeWorld::new();
        let switch = switch(&world, RetentionSettings::default());
        set_database_ahead(&world, Span::days(365)).await;
        assert_eq!(switch.stopped().await.unwrap(), Some(Stopped::ClockSkew));
        set_database_ahead(&world, Span::ZERO).await;
        assert_eq!(switch.stopped().await.unwrap(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_scrape_reports_the_pause_the_skew_and_the_holds() {
        let world = FakeWorld::new();
        let settings = RetentionSettings {
            paused: true,
            ..RetentionSettings::default()
        };
        let switch = switch(&world, settings);
        set_database_ahead(&world, Span::seconds(10)).await;
        let ((), metrics) = recorded(async {
            switch.refresh_metrics().await.unwrap();
            assert!(!switch.allows("trash.purge").await.unwrap());
        })
        .await;
        assert_eq!(metrics.value(metrics::PAUSED, &SHARD), Some(1.0));
        assert_eq!(metrics.value(metrics::CLOCK_SKEW, &SHARD), Some(10.0));
        assert_eq!(metrics.value(metrics::ACTIVE_HOLDS, &SHARD), Some(0.0));
        let ((), again) = recorded(async { switch.refresh_metrics().await.unwrap() }).await;
        assert_eq!(again.value(metrics::PAUSED, &SHARD), None, "within 15 s");
    }

    #[tokio::test]
    async fn a_job_without_a_switch_is_not_stopped() {
        assert!(allows(None, "trash.purge").await.unwrap());
        let world = FakeWorld::new();
        let switch = switch(&world, RetentionSettings::default());
        assert!(allows(Some(&switch), "trash.purge").await.unwrap());
    }
}
