//! The content a pre-commit run reads, by where the upload holds it (decision C17).

use bytes::Bytes;
use rustdrive_domain::{Blob, KekVersion};

use crate::content::StagedBlob;

/// Where an upload's plaintext can be read from before its commit.
#[derive(Debug, Clone)]
pub enum HookContent {
    /// A simple upload: the whole body, before anything is staged.
    Memory(Bytes),
    /// A resumable upload: the staged object (after `finish_staging`, before the copy) and the
    /// upload's DEK wrapped under `kek_version`.
    Staged {
        staged: StagedBlob,
        wrapped_dek: Vec<u8>,
        kek_version: KekVersion,
    },
    /// Content already stored as a blob: the source of `reuse_content` (S3 `CopyObject`), or
    /// a file-request upload's blob whose row is not committed yet.
    Blob(Blob),
}

impl HookContent {
    /// The plaintext size.
    pub fn size(&self) -> u64 {
        match self {
            HookContent::Memory(data) => data.len() as u64,
            HookContent::Staged { staged, .. } => staged.plaintext_len,
            HookContent::Blob(blob) => blob.size,
        }
    }
}
