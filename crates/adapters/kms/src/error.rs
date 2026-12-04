//! Errors of building an adapter, and the `AppError`s the adapters answer with.
//!
//! No message here contains key material, tokens or the contents of a key file.

use std::path::PathBuf;

use rustdrive_application::{AppError, ErrorCode};

/// Why an adapter could not be built from its configuration.
#[derive(Debug, thiserror::Error)]
pub enum SetupError {
    #[error("{key} is required for this KMS backend")]
    Missing { key: &'static str },
    #[error("cannot read the KMS key file {}: {kind}", path.display())]
    Io {
        path: PathBuf,
        kind: std::io::ErrorKind,
    },
    #[error(
        "the KMS key file {} is accessible by other users (mode {mode:o}); run `chmod 600` on it",
        path.display()
    )]
    Permissions { path: PathBuf, mode: u32 },
    #[error("the KMS key file {} must be a regular file", path.display())]
    NotAFile { path: PathBuf },
    #[error("the KMS key file {} must hold exactly 64 hex characters (32 bytes)", path.display())]
    Malformed { path: PathBuf },
    #[error("cannot build the Vault client: {0}")]
    Client(String),
    #[error("the system random generator failed")]
    Random,
}

impl SetupError {
    pub(crate) fn io(path: &std::path::Path, err: &std::io::Error) -> Self {
        Self::Io {
            path: path.to_owned(),
            kind: err.kind(),
        }
    }
}

/// The ciphertext was altered, truncated or wrapped under another key.
pub(crate) fn integrity() -> AppError {
    AppError::new(ErrorCode::Integrity, "wrapped key does not verify")
}

/// The KMS could not be reached or failed transiently.
pub(crate) fn unavailable(source: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> AppError {
    AppError::unavailable("the KMS is unavailable").with_source(source)
}
