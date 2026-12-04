//! Durable state of a resumable (tus) upload, so any node can take the next chunk.

use std::fmt;

use crate::Timestamp;
use crate::ids::{NodeId, SubjectId, TenantId, UploadId};
use crate::name::NodeName;
use crate::tenant::{Cipher, KekVersion};

/// What the upload creates when it completes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UploadTarget {
    /// A new file `name` in folder `parent`.
    NewFile { parent: NodeId, name: NodeName },
    /// A new version of an existing file.
    NewVersion { file: NodeId },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadState {
    /// Accepting chunks.
    Active,
    /// All bytes received; the commit transaction is running or retrying.
    Committing,
    Completed,
    /// Terminated by the client or expired; staging is being removed.
    Aborted,
}

impl UploadState {
    pub fn as_str(self) -> &'static str {
        match self {
            UploadState::Active => "active",
            UploadState::Committing => "committing",
            UploadState::Completed => "completed",
            UploadState::Aborted => "aborted",
        }
    }
}

/// One stored multipart part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadPart {
    pub number: u16,
    pub etag: String,
}

/// tus chunks must be a multiple of this size except the last one (decision A7): the S3
/// minimum part size.
pub const CHUNK_MULTIPLE: u64 = 5 * 1024 * 1024;

#[derive(Clone, PartialEq, Eq)]
pub struct Upload {
    pub id: UploadId,
    pub tenant: TenantId,
    pub created_by: SubjectId,
    pub target: UploadTarget,
    pub mime_type: String,
    /// Total plaintext length (`Upload-Length`).
    pub length: u64,
    /// Plaintext bytes received and stored (`Upload-Offset`).
    pub offset: u64,
    pub staging_key: String,
    pub multipart_id: Option<String>,
    pub parts: Vec<UploadPart>,
    /// Random DEK (tus uploads never use convergent DEKs, decision A7), wrapped by the KEK.
    pub wrapped_dek: Vec<u8>,
    pub kek_version: KekVersion,
    pub cipher: Cipher,
    /// Serialized encryptor and SHA-256 state, sealed under the tenant KEK `kek_version` (never
    /// under the upload's DEK, whose nonce space belongs to the blob), so the database never
    /// holds plaintext-derived state in the clear.
    pub sealed_state: Vec<u8>,
    pub state: UploadState,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub expires_at: Timestamp,
}

impl Upload {
    pub fn is_complete(&self) -> bool {
        self.offset == self.length
    }

    /// A7: every chunk but the last is a whole multiple of [`CHUNK_MULTIPLE`].
    pub fn chunk_size_allowed(&self, chunk_len: u64) -> bool {
        let ends_upload = self.offset.saturating_add(chunk_len) == self.length;
        ends_upload || (chunk_len > 0 && chunk_len.is_multiple_of(CHUNK_MULTIPLE))
    }
}

impl fmt::Debug for Upload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Upload")
            .field("id", &self.id)
            .field("tenant", &self.tenant)
            .field("target", &self.target)
            .field("length", &self.length)
            .field("offset", &self.offset)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn upload(length: u64, offset: u64) -> Upload {
        let at = time::macros::datetime!(2026-12-04 12:00 UTC);
        Upload {
            id: UploadId::from_uuid(Uuid::from_u128(1)),
            tenant: TenantId::from_uuid(Uuid::from_u128(2)),
            created_by: SubjectId::new("alice"),
            target: UploadTarget::NewVersion {
                file: NodeId::from_uuid(Uuid::from_u128(3)),
            },
            mime_type: "application/octet-stream".into(),
            length,
            offset,
            staging_key: "staging/x".into(),
            multipart_id: None,
            parts: Vec::new(),
            wrapped_dek: Vec::new(),
            kek_version: KekVersion::FIRST,
            cipher: Cipher::default(),
            sealed_state: Vec::new(),
            state: UploadState::Active,
            created_at: at,
            updated_at: at,
            expires_at: at,
        }
    }

    #[test]
    fn chunks_are_multiples_of_5_mib_except_the_last() {
        let u = upload(12 * 1024 * 1024, 0);
        assert!(u.chunk_size_allowed(CHUNK_MULTIPLE));
        assert!(u.chunk_size_allowed(2 * CHUNK_MULTIPLE));
        assert!(!u.chunk_size_allowed(1024));
        assert!(!u.chunk_size_allowed(0));
        let last = upload(12 * 1024 * 1024, 2 * CHUNK_MULTIPLE);
        assert!(
            last.chunk_size_allowed(2 * 1024 * 1024),
            "the final chunk may be short"
        );
    }

    #[test]
    fn complete_when_offset_reaches_length() {
        assert!(upload(10, 10).is_complete());
        assert!(!upload(10, 9).is_complete());
    }
}
