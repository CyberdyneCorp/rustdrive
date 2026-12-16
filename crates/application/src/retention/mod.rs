//! Retention and legal hold (change `retention-legal-hold-worm`): the settings, the switch of
//! automatic deletion, the metrics, and the contract suites of the repositories.
//!
//! [`RetentionSettings`] is `retention.*`. [`AutomaticDeletion`] says whether the background jobs
//! may delete. `contract` (feature `fakes`) is the suite every adapter of
//! [`RetentionRepo`](crate::ports::RetentionRepo) and
//! [`LegalHoldRepo`](crate::ports::LegalHoldRepo) passes, `contract::due` that
//! of [`RetentionDue`](crate::ports::RetentionDue). The rules are in
//! [`rustdrive_domain::retention`] and [`rustdrive_domain::legal_hold`].

mod automatic;
pub mod metrics;
#[cfg(test)]
pub(crate) mod testing;

pub(crate) use automatic::allows;
pub use automatic::{AutomaticDeletion, Stopped};

#[cfg(any(test, feature = "fakes"))]
pub mod contract;

use std::time::Duration;

/// `retention.*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetentionSettings {
    /// How long a confirmed policy change that can delete sooner waits before it applies (R3).
    pub shorten_delay: Duration,
    /// How far the database's clock may be from the worker's before automatic deletion stops
    /// (R17).
    pub max_clock_skew: Duration,
    /// No automatic permanent deletion: the trash purge, version pruning and blob GC delete
    /// nothing (R18).
    pub paused: bool,
    /// Pause between two passes of version pruning (R4).
    pub prune_interval: Duration,
}

impl Default for RetentionSettings {
    fn default() -> Self {
        Self {
            shorten_delay: Duration::from_hours(72),
            max_clock_skew: Duration::from_secs(300),
            paused: false,
            prune_interval: Duration::from_hours(1),
        }
    }
}
