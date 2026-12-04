//! The virus scanner (`virus_scan.backend`), the worker's `virus_scan` job and the
//! quarantine sweep.

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::content::ContentKeys;
use rustdrive_application::ports::VirusScanPort;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::usecases::virus_scan::{QuarantineSweep, VirusScanJob};
use rustdrive_clamav::{ClamdScanner, ClamdSettings, EicarScanner};
use rustdrive_postgres::Database;

use crate::config::{Config, VirusScanBackend, VirusScanConfig};

/// The kind's default cluster-wide cap on running scans.
pub const MAX_RUNNING_SCANS: u32 = 4;

/// The configured scanner. The fake one is refused without `virus_scan.allow_fake`, even when
/// configuration validation was skipped.
pub fn scanner(config: &VirusScanConfig) -> anyhow::Result<Arc<dyn VirusScanPort>> {
    match config.backend {
        VirusScanBackend::Clamav => Ok(Arc::new(ClamdScanner::new(ClamdSettings {
            addr: config.clamd_addr.clone(),
            timeout: Duration::from_secs(config.timeout_seconds.max(1)),
            max_stream_bytes: config.max_stream_bytes,
        }))),
        VirusScanBackend::Fake if config.allow_fake => {
            tracing::warn!(
                "virus_scan.backend = \"fake\": file-request uploads are released unscanned \
                 (only the EICAR test string is caught); never use it in production"
            );
            Ok(Arc::new(EicarScanner))
        }
        VirusScanBackend::Fake => {
            anyhow::bail!("virus_scan.backend = \"fake\" needs virus_scan.allow_fake")
        }
    }
}

/// The quarantine sweep, deleting uploads quarantined longer than
/// `virus_scan.quarantine_max_age_hours`.
pub fn sweep(config: &Config, db: &Database) -> QuarantineSweep {
    let max_age = Duration::from_secs(config.virus_scan.quarantine_max_age_hours * 60 * 60);
    QuarantineSweep::new(
        super::postgres::unit_of_work(db),
        Arc::new(SystemClock),
        max_age,
    )
}

/// The `virus_scan` job handler.
pub fn job(config: &Config, db: &Database) -> anyhow::Result<VirusScanJob> {
    Ok(VirusScanJob::new(
        super::postgres::unit_of_work(db),
        Arc::new(super::blob::blob_store(config)?),
        ContentKeys::new(super::kms::kms(config)),
        scanner(&config.virus_scan)?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fake_scanner_needs_the_opt_in() {
        let mut config = VirusScanConfig {
            backend: VirusScanBackend::Fake,
            ..VirusScanConfig::default()
        };
        let err = scanner(&config).unwrap_err().to_string();
        assert!(err.contains("virus_scan.allow_fake"), "{err}");
        config.allow_fake = true;
        assert!(format!("{:?}", scanner(&config).unwrap()).contains("EicarScanner"));
    }

    #[test]
    fn clamav_is_the_default() {
        let scanner = scanner(&VirusScanConfig::default()).unwrap();
        let shown = format!("{scanner:?}");
        assert!(shown.contains("ClamdScanner"), "{shown}");
        assert!(shown.contains("127.0.0.1:3310"), "{shown}");
    }
}
