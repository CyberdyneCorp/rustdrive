//! `retention.*` (change `retention-legal-hold-worm`, decisions R3, R4, R17 and R18): the delay
//! of policy changes that can delete sooner, and what stops automatic deletion.

use std::time::Duration;

use rustdrive_application::retention::RetentionSettings;
use serde::{Deserialize, Serialize};

use super::{Config, ConfigError};

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct RetentionConfig {
    /// Hours a confirmed policy change that can delete sooner waits before it applies.
    pub shorten_delay_hours: u64,
    /// The largest difference between the database's clock and the worker's with which content is
    /// still deleted automatically.
    pub max_clock_skew_seconds: u64,
    /// Stops all automatic permanent deletion; set before the first start of a restored
    /// database.
    pub paused: bool,
    /// Pause between two passes of version pruning.
    pub prune_interval_seconds: u64,
}

impl Default for RetentionConfig {
    fn default() -> Self {
        Self {
            shorten_delay_hours: 72,
            max_clock_skew_seconds: 300,
            paused: false,
            prune_interval_seconds: 3600,
        }
    }
}

impl RetentionConfig {
    /// The bounds checked at startup, as `(key, value, min, max)`. The delay cannot be turned
    /// off: it is what a mistaken policy is cancelled in.
    pub fn limits(&self) -> [(&'static str, u64, u64, u64); 3] {
        [
            (
                "retention.shorten_delay_hours",
                self.shorten_delay_hours,
                1,
                720,
            ),
            (
                "retention.max_clock_skew_seconds",
                self.max_clock_skew_seconds,
                1,
                3600,
            ),
            (
                "retention.prune_interval_seconds",
                self.prune_interval_seconds,
                60,
                24 * 60 * 60,
            ),
        ]
    }

    pub fn settings(&self) -> RetentionSettings {
        RetentionSettings {
            shorten_delay: Duration::from_secs(self.shorten_delay_hours * 60 * 60),
            max_clock_skew: Duration::from_secs(self.max_clock_skew_seconds),
            paused: self.paused,
            prune_interval: Duration::from_secs(self.prune_interval_seconds),
        }
    }
}

impl Config {
    pub(crate) fn ensure_retention_settings(&self) -> Result<(), ConfigError> {
        for (key, value, min, max) in self.retention.limits() {
            if !(min..=max).contains(&value) {
                return Err(ConfigError::Invalid(format!(
                    "{key} must be between {min} and {max}, not {value}"
                )));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::result_large_err, reason = "figment::Jail's closure signature")]
mod tests {
    use std::time::Duration;

    use figment::Jail;
    use rustdrive_application::retention::RetentionSettings;

    use crate::config::Config;

    #[test]
    fn retention_settings_have_their_defaults() {
        Jail::expect_with(|_| {
            let c = Config::load(None).unwrap();
            c.ensure_retention_settings().unwrap();
            assert_eq!(c.retention.shorten_delay_hours, 72);
            assert_eq!(c.retention.max_clock_skew_seconds, 300);
            assert!(!c.retention.paused);
            assert_eq!(c.retention.prune_interval_seconds, 3600);
            assert_eq!(c.app_settings().retention, RetentionSettings::default());
            Ok(())
        });
    }

    #[test]
    fn retention_settings_come_from_the_environment() {
        Jail::expect_with(|jail| {
            jail.set_env("RUSTDRIVE_RETENTION__SHORTEN_DELAY_HOURS", "24");
            jail.set_env("RUSTDRIVE_RETENTION__MAX_CLOCK_SKEW_SECONDS", "60");
            jail.set_env("RUSTDRIVE_RETENTION__PAUSED", "true");
            jail.set_env("RUSTDRIVE_RETENTION__PRUNE_INTERVAL_SECONDS", "600");
            let c = Config::load(None).unwrap();
            c.ensure_retention_settings().unwrap();
            let expected = RetentionSettings {
                shorten_delay: Duration::from_hours(24),
                max_clock_skew: Duration::from_mins(1),
                paused: true,
                prune_interval: Duration::from_mins(10),
            };
            assert_eq!(c.app_settings().retention, expected);
            Ok(())
        });
    }

    #[test]
    fn each_retention_setting_out_of_bounds_is_refused() {
        Jail::expect_with(|jail| {
            for (variable, values, key) in [
                (
                    "SHORTEN_DELAY_HOURS",
                    ["0", "721"],
                    "retention.shorten_delay_hours",
                ),
                (
                    "MAX_CLOCK_SKEW_SECONDS",
                    ["0", "3601"],
                    "retention.max_clock_skew_seconds",
                ),
                (
                    "PRUNE_INTERVAL_SECONDS",
                    ["59", "86401"],
                    "retention.prune_interval_seconds",
                ),
            ] {
                for value in values {
                    jail.clear_env();
                    jail.set_env(format!("RUSTDRIVE_RETENTION__{variable}"), value);
                    let c = Config::load(None).unwrap();
                    let err = c.ensure_retention_settings().unwrap_err().to_string();
                    assert!(err.contains(key) && err.contains(value), "{err}");
                }
            }
            for (variable, value) in [("PAUSED", "maybe"), ("UNKNOWN", "1")] {
                jail.clear_env();
                jail.set_env(format!("RUSTDRIVE_RETENTION__{variable}"), value);
                assert!(Config::load(None).is_err(), "{variable}");
            }
            Ok(())
        });
    }
}
