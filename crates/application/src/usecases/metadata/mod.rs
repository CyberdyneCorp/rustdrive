//! Namespaced metadata documents: get, put, merge patch and delete (W2-METADATA, tasks 1.2 to
//! 1.5). Callers pass a [`MetadataWriter`](rustdrive_domain::MetadataWriter); the namespace
//! write rule is the domain's.

use rustdrive_domain::metadata::MAX_DOC_BYTES;

/// The `metadata` config section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MetadataSettings {
    /// Largest document, in serialized bytes (413 above it).
    pub max_doc_bytes: usize,
}

impl Default for MetadataSettings {
    fn default() -> Self {
        Self {
            max_doc_bytes: MAX_DOC_BYTES,
        }
    }
}
