//! `thumbnails.*` (change `thumbnails-previews`, decisions TH5 and TH12): the switch and the
//! limits of one decode. How many decodes run at once is the job kind's
//! (`jobs.kinds.thumbnail.max_running`).

use std::time::Duration;

use rustdrive_application::thumbnails::ThumbnailSettings;
use serde::{Deserialize, Serialize};

use super::{Config, ConfigError};

const MIB: u64 = 1024 * 1024;

/// The most memory a 32-bit WebAssembly sandbox can address.
const MAX_SANDBOX_BYTES: u64 = 4096 * MIB;

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ThumbnailsConfig {
    /// Off: no file offers a thumbnail and none is made or served; stored ones stay until
    /// `rustdrive admin thumbnails purge`.
    pub enabled: bool,
    /// The largest file decoded, in bytes.
    pub max_source_bytes: u64,
    /// The most pixels a picture may declare, checked from its header before decoding.
    pub max_pixels: u64,
    /// The sandbox's memory, the file included, in bytes.
    pub memory_bytes: u64,
    /// How long one decode may run, in milliseconds.
    pub timeout_ms: u64,
}

impl Default for ThumbnailsConfig {
    fn default() -> Self {
        let app = ThumbnailSettings::default();
        Self {
            enabled: app.enabled,
            max_source_bytes: app.max_source_bytes,
            max_pixels: app.max_pixels,
            memory_bytes: app.memory_bytes,
            timeout_ms: u64::try_from(app.timeout.as_millis()).unwrap_or(u64::MAX),
        }
    }
}

impl ThumbnailsConfig {
    /// The bounds checked at startup, as `(key, value, min, max)`.
    pub fn limits(&self) -> [(&'static str, u64, u64, u64); 4] {
        [
            (
                "thumbnails.max_source_bytes",
                self.max_source_bytes,
                MIB,
                1024 * MIB,
            ),
            (
                "thumbnails.max_pixels",
                self.max_pixels,
                1_000_000,
                500_000_000,
            ),
            (
                "thumbnails.memory_bytes",
                self.memory_bytes,
                32 * MIB,
                MAX_SANDBOX_BYTES,
            ),
            ("thumbnails.timeout_ms", self.timeout_ms, 100, 120_000),
        ]
    }

    pub fn settings(&self) -> ThumbnailSettings {
        ThumbnailSettings {
            enabled: self.enabled,
            // Set by the wiring from the embedded module (`crate::thumbnails`).
            decoder: None,
            max_source_bytes: self.max_source_bytes,
            max_pixels: self.max_pixels,
            memory_bytes: self.memory_bytes,
            timeout: Duration::from_millis(self.timeout_ms),
        }
    }
}

impl Config {
    /// Each bound, and room in the sandbox for the file it holds.
    pub(crate) fn ensure_thumbnail_settings(&self) -> Result<(), ConfigError> {
        let t = &self.thumbnails;
        for (key, value, min, max) in t.limits() {
            if !(min..=max).contains(&value) {
                return Err(ConfigError::Invalid(format!(
                    "{key} must be between {min} and {max}, not {value}"
                )));
            }
        }
        if t.memory_bytes <= t.max_source_bytes {
            return Err(ConfigError::Invalid(format!(
                "thumbnails.memory_bytes ({}) must be larger than thumbnails.max_source_bytes \
                 ({}): the sandbox holds the file",
                t.memory_bytes, t.max_source_bytes
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::result_large_err, reason = "figment::Jail's closure signature")]
mod tests {
    use std::time::Duration;

    use figment::Jail;
    use rustdrive_application::thumbnails::ThumbnailSettings;

    use super::MIB;
    use crate::config::Config;

    #[test]
    fn thumbnails_are_on_by_default_with_the_designs_limits() {
        Jail::expect_with(|_| {
            let c = Config::load(None).unwrap();
            c.ensure_thumbnail_settings().unwrap();
            let t = &c.thumbnails;
            assert!(t.enabled, "on after an upgrade too (TH12)");
            assert_eq!(t.max_source_bytes, 64 * MIB);
            assert_eq!(t.max_pixels, 50_000_000);
            assert_eq!(t.memory_bytes, 256 * MIB);
            assert_eq!(t.timeout_ms, 10_000);
            assert_eq!(c.app_settings().thumbnails, ThumbnailSettings::default());
            Ok(())
        });
    }

    #[test]
    fn thumbnail_settings_come_from_the_environment() {
        Jail::expect_with(|jail| {
            jail.set_env("RUSTDRIVE_THUMBNAILS__ENABLED", "false");
            jail.set_env("RUSTDRIVE_THUMBNAILS__MAX_SOURCE_BYTES", "8388608");
            jail.set_env("RUSTDRIVE_THUMBNAILS__MAX_PIXELS", "20000000");
            jail.set_env("RUSTDRIVE_THUMBNAILS__MEMORY_BYTES", "134217728");
            jail.set_env("RUSTDRIVE_THUMBNAILS__TIMEOUT_MS", "2500");
            let c = Config::load(None).unwrap();
            c.ensure_thumbnail_settings().unwrap();
            let expected = ThumbnailSettings {
                enabled: false,
                decoder: None,
                max_source_bytes: 8 * MIB,
                max_pixels: 20_000_000,
                memory_bytes: 128 * MIB,
                timeout: Duration::from_millis(2500),
            };
            assert_eq!(c.app_settings().thumbnails, expected);
            Ok(())
        });
    }

    #[test]
    fn each_thumbnail_setting_out_of_bounds_is_refused() {
        Jail::expect_with(|jail| {
            for (variable, values, key) in [
                (
                    "MAX_SOURCE_BYTES",
                    ["1048575", "1073741825"],
                    "thumbnails.max_source_bytes",
                ),
                (
                    "MAX_PIXELS",
                    ["999999", "500000001"],
                    "thumbnails.max_pixels",
                ),
                (
                    "MEMORY_BYTES",
                    ["33554431", "4294967297"],
                    "thumbnails.memory_bytes",
                ),
                ("TIMEOUT_MS", ["99", "120001"], "thumbnails.timeout_ms"),
            ] {
                for value in values {
                    jail.clear_env();
                    jail.set_env(format!("RUSTDRIVE_THUMBNAILS__{variable}"), value);
                    let c = Config::load(None).unwrap();
                    let err = c.ensure_thumbnail_settings().unwrap_err().to_string();
                    assert!(err.contains(key) && err.contains(value), "{err}");
                }
            }
            for (variable, value) in [("ENABLED", "maybe"), ("UNKNOWN", "1")] {
                jail.clear_env();
                jail.set_env(format!("RUSTDRIVE_THUMBNAILS__{variable}"), value);
                assert!(Config::load(None).is_err(), "{variable}");
            }
            Ok(())
        });
    }

    #[test]
    fn the_sandbox_must_hold_the_largest_file() {
        Jail::expect_with(|jail| {
            jail.set_env("RUSTDRIVE_THUMBNAILS__MAX_SOURCE_BYTES", "67108864");
            jail.set_env("RUSTDRIVE_THUMBNAILS__MEMORY_BYTES", "67108864");
            let c = Config::load(None).unwrap();
            let err = c.ensure_thumbnail_settings().unwrap_err().to_string();
            assert!(err.contains("thumbnails.memory_bytes"), "{err}");
            jail.set_env("RUSTDRIVE_THUMBNAILS__MEMORY_BYTES", "67108865");
            Config::load(None)
                .unwrap()
                .ensure_thumbnail_settings()
                .unwrap();
            Ok(())
        });
    }
}
