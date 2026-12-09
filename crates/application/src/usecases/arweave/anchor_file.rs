//! The anchor-only proof of existence (task 3.3; decisions C10 and C27).
//!
//! An anchor-only archive uploads `{sha256, size, mimeType, at}` and no file bytes: the
//! SHA-256 of the version's plaintext, its size and MIME type, and the time the proof was made
//! (whole seconds, RFC 3339). With `sites/build.rs`, this is the only publishing file allowed
//! to open the decrypting reader, and it only hashes what it reads: nothing decrypted leaves
//! this module but the digest.
//!
//! The proof's encoded length depends only on the size, the MIME type and the fixed-width
//! fields, so the estimate prices exactly the bytes the upload sends.

use bytes::Bytes;
use futures::TryStreamExt;
use rustdrive_domain::{Blob, Timestamp};
use serde_json::json;
use sha2::{Digest, Sha256};
use time::format_description::well_known::Rfc3339;

use crate::content::{ContentKeys, read_range};
use crate::error::AppError;
use crate::ports::BlobStore;
use crate::ports::arweave::Tag;
use crate::uow::UnitOfWork;

/// The `Type` tag of anchor-only items.
pub const PROOF_TYPE: &str = "proof-of-existence";

/// A proof of existence of one version's plaintext.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnchorProof {
    pub sha256: [u8; 32],
    pub size: u64,
    pub mime_type: String,
    pub at: Timestamp,
}

impl AnchorProof {
    /// The item's data: `{"sha256": <hex>, "size": n, "mimeType": "..", "at": "<RFC 3339>"}`.
    pub fn to_bytes(&self) -> Result<Bytes, AppError> {
        let at = self
            .at
            .replace_nanosecond(0)
            .map_err(AppError::internal)?
            .to_offset(time::UtcOffset::UTC)
            .format(&Rfc3339)
            .map_err(AppError::internal)?;
        let value = json!({
            "sha256": hex(&self.sha256),
            "size": self.size,
            "mimeType": self.mime_type,
            "at": at,
        });
        Ok(Bytes::from(value.to_string()))
    }

    /// The encoded length of the proof of a `size`-byte file of type `mime_type`: what the
    /// estimate prices. Every other field has a fixed width.
    pub fn encoded_len(size: u64, mime_type: &str) -> Result<u64, AppError> {
        let sample = AnchorProof {
            sha256: [0; 32],
            size,
            mime_type: mime_type.to_owned(),
            at: Timestamp::UNIX_EPOCH,
        };
        Ok(sample.to_bytes()?.len() as u64)
    }

    /// The item's tags: JSON, signed by the installation wallet, typed as a proof.
    pub fn tags() -> Vec<Tag> {
        vec![
            Tag::new("Content-Type", "application/json"),
            Tag::new("App-Name", "Rustdrive"),
            Tag::new("Type", PROOF_TYPE),
        ]
    }
}

/// The SHA-256 of `blob`'s plaintext, read through the decrypting reader. The DEK is unwrapped
/// in a short transaction that ends before the content is read. A shredded blob or KEK is
/// `content_destroyed`; an integrity failure ends with `integrity`.
pub async fn plaintext_sha256(
    store: &dyn BlobStore,
    keys: &ContentKeys,
    uow: &dyn UnitOfWork,
    blob: &Blob,
) -> Result<[u8; 32], AppError> {
    let mut tx = uow.begin().await?;
    let dek = keys.dek_for_blob(tx.tenants(), blob).await?;
    drop(tx);
    let mut plaintext = read_range(store, blob, &dek, 0..blob.size).await?;
    let mut hasher = Sha256::new();
    while let Some(chunk) = plaintext.try_next().await? {
        hasher.update(&chunk);
    }
    Ok(hasher.finalize().into())
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(64), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_proof_holds_only_the_digest_and_metadata_and_its_length_is_known_in_advance() {
        let at = time::macros::datetime!(2026-12-06 10:11:12.345 UTC);
        let proof = AnchorProof {
            sha256: [0xab; 32],
            size: 1234,
            mime_type: "text/plain".into(),
            at,
        };
        let bytes = proof.to_bytes().unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let keys: Vec<&String> = value.as_object().unwrap().keys().collect();
        assert_eq!(keys.len(), 4);
        assert_eq!(value["sha256"], "ab".repeat(32));
        assert_eq!(value["size"], 1234);
        assert_eq!(value["mimeType"], "text/plain");
        assert_eq!(value["at"], "2026-12-06T10:11:12Z");
        let len = AnchorProof::encoded_len(1234, "text/plain").unwrap();
        assert_eq!(len, bytes.len() as u64);
        assert!(AnchorProof::tags().contains(&Tag::new("Type", PROOF_TYPE)));
    }
}
