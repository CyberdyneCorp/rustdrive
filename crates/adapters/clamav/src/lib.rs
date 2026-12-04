//! Virus scanners behind the application
//! [`VirusScanPort`](rustdrive_application::ports::VirusScanPort) (design D-2.7, decision B10).
//!
//! - [`ClamdScanner`]: streams content to `clamd` over TCP with the `INSTREAM` command, in
//!   frames of at most [`FRAME_BYTES`], so memory stays bounded whatever the file size. The
//!   whole exchange has a deadline; an unreachable, slow or failing clamd is `unavailable`
//!   (the `virus_scan` job retries). Content larger than the configured limit, or than clamd's
//!   own `StreamMaxLength`, is `payload_too_large`: retrying cannot help, so the file stays
//!   quarantined and the job is dead-lettered.
//! - [`EicarScanner`]: flags the EICAR test string anywhere in the content and nothing else.
//!   For development and tests only (`virus_scan.backend = "fake"`).

mod clamd;
mod eicar;

pub use clamd::{ClamdScanner, ClamdSettings, FRAME_BYTES};
pub use eicar::{EICAR, EICAR_SIGNATURE, EicarScanner};
