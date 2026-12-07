//! `gc.*`: blob garbage collection by the `blob.gc` and `blob.reconcile` singletons (phase 7,
//! decisions S8 and S9).

use serde::{Deserialize, Serialize};

use super::ConfigError;

/// The shortest grace period `gc.mode = "enforce"` accepts: a day, so an operator can still
/// restore what a mistaken delete released.
pub const MIN_ENFORCED_GRACE_HOURS: u64 = 24;

/// `gc.mode`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GcMode {
    /// Neither singleton does anything.
    Off,
    /// Report what would be reclaimed (blobs, bytes, orphans) and delete nothing.
    #[default]
    DryRun,
    /// Delete unreferenced blobs and orphan objects once their grace period has passed.
    Enforce,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct GcConfig {
    pub mode: GcMode,
    /// How long a blob stays unreferenced, or an object without a row, before it is deleted.
    pub grace_hours: u64,
    /// Blobs claimed per sweep transaction.
    pub batch: u32,
}

impl Default for GcConfig {
    fn default() -> Self {
        Self {
            mode: GcMode::DryRun,
            grace_hours: 168,
            batch: 500,
        }
    }
}

impl GcConfig {
    /// The bounds checked at startup, as `(key, value, min, max)`.
    pub fn limits(&self) -> [(&'static str, u64, u64, u64); 2] {
        [
            ("gc.grace_hours", self.grace_hours, 1, 24 * 365),
            ("gc.batch", self.batch.into(), 1, 10_000),
        ]
    }

    /// Deleting needs at least [`MIN_ENFORCED_GRACE_HOURS`]. Tests that collect sooner drive
    /// the use cases with an injected clock instead of this setting.
    pub fn ensure_safe(&self) -> Result<(), ConfigError> {
        if self.mode == GcMode::Enforce && self.grace_hours < MIN_ENFORCED_GRACE_HOURS {
            return Err(ConfigError::Invalid(format!(
                "gc.mode = \"enforce\" needs gc.grace_hours of at least \
                 {MIN_ENFORCED_GRACE_HOURS}, not {}",
                self.grace_hours
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::result_large_err, reason = "figment::Jail's closure signature")]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn gc_reports_by_default_and_reads_the_environment() {
        figment::Jail::expect_with(|jail| {
            let c = Config::load(None).unwrap();
            assert_eq!(c.gc.mode, GcMode::DryRun);
            assert_eq!((c.gc.grace_hours, c.gc.batch), (168, 500));
            jail.set_env("RUSTDRIVE_GC__MODE", "enforce");
            jail.set_env("RUSTDRIVE_GC__GRACE_HOURS", "48");
            jail.set_env("RUSTDRIVE_GC__BATCH", "50");
            let c = Config::load(None).unwrap();
            assert_eq!(c.gc.mode, GcMode::Enforce);
            assert_eq!((c.gc.grace_hours, c.gc.batch), (48, 50));
            c.gc.ensure_safe().unwrap();
            Ok(())
        });
    }

    #[test]
    fn enforcing_needs_a_day_of_grace_and_dry_run_does_not() {
        let mut gc = GcConfig {
            mode: GcMode::Enforce,
            grace_hours: 23,
            ..GcConfig::default()
        };
        let err = gc.ensure_safe().unwrap_err().to_string();
        assert!(err.contains("gc.grace_hours"), "{err}");
        gc.grace_hours = 24;
        gc.ensure_safe().unwrap();
        gc.mode = GcMode::DryRun;
        gc.grace_hours = 1;
        gc.ensure_safe().unwrap();
    }
}
