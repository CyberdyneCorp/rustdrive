//! Virus scanning of file-request uploads before they leave quarantine (design D-2.7, B9, B10).
//!
//! The `virus_scan` job streams a quarantined file's decrypted bytes here. Adapter: clamd
//! `INSTREAM` (`crates/adapters/clamav`). The fake flags the EICAR test string, so tests need
//! no clamd.

use std::fmt;

use async_trait::async_trait;

use crate::error::AppError;
use crate::ports::blob_store::ByteStream;

/// The scanner's verdict.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ScanVerdict {
    Clean,
    /// The scanner's signature name, for the audit entry.
    Infected(String),
}

#[async_trait]
pub trait VirusScanPort: Send + Sync + fmt::Debug {
    /// Scans `content` with bounded memory. An unreachable scanner is `unavailable`: the file
    /// stays quarantined and the job retries.
    async fn scan(&self, content: ByteStream) -> Result<ScanVerdict, AppError>;
}
