//! Retention and legal hold (change `retention-legal-hold-worm`): the settings, the gate every
//! deletion passes, the moves that keep their holds, the switch of automatic deletion, the
//! metrics, and the contract suites of the repositories.
//!
//! [`RetentionSettings`] is `retention.*`. [`gate`] is asked before content is deleted for good or
//! made unreadable; [`moves`] is how a subtree changes parent. [`AutomaticDeletion`] says whether
//! the background jobs may delete. [`operator`] and [`recheck`] are what the operator's commands
//! read: the state of automatic deletion, the holds, and what a restore lost. `contract` (feature `fakes`) is the suite every adapter of
//! [`RetentionRepo`](crate::ports::RetentionRepo) and
//! [`LegalHoldRepo`](crate::ports::LegalHoldRepo) passes, `contract::due` that of
//! [`RetentionDue`](crate::ports::RetentionDue). The rules are in
//! [`rustdrive_domain::retention`] and [`rustdrive_domain::legal_hold`].

mod automatic;
#[cfg(any(test, feature = "fakes"))]
pub mod contract;
pub mod gate;
pub mod metrics;
pub mod moves;
pub mod operator;
pub mod recheck;
#[cfg(test)]
pub(crate) mod testing;
#[cfg(test)]
mod tests;

pub(crate) use automatic::allows;
pub use automatic::{AutomaticDeletion, Stopped};
pub use gate::{DeletionLock, Refusal, RefusedOperation, lock_deletions, recorded};
pub use moves::{Mover, move_subtree, restore_subtree};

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
