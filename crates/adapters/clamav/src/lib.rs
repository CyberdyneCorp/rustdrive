//! Virus scanners behind the application
//! [`VirusScanPort`](rustdrive_application::ports::VirusScanPort) (design D-2.7, decision B10).
//!
//! - [`ClamdScanner`]: streams content to `clamd` over TCP with the `INSTREAM` command, in
//!   frames of at most [`FRAME_BYTES`], so memory stays bounded whatever the file size. Each
//!   step of the exchange has a deadline; an unreachable, slow or failing clamd is
//!   `unavailable` (the `virus_scan` job retries). Content larger than the configured limit,
//!   than clamd's own `StreamMaxLength`, or whose scan clamd cut short at one of its limits
//!   (`AlertExceedsMax`), is `payload_too_large`: retrying cannot help, so the file stays
//!   quarantined and the job is dead-lettered. Only a complete stream can come back clean.
//! - [`EicarScanner`]: flags the EICAR test string anywhere in the content and nothing else.
//!   For development and tests only (`virus_scan.backend = "fake"`).

mod clamd;
mod eicar;

pub use clamd::{ClamdScanner, ClamdSettings, FRAME_BYTES};
pub use eicar::{EICAR, EICAR_SIGNATURE, EicarScanner};
