//! Decrypting reads of a staged object: the content of a resumable upload after
//! `finish_staging` and before its commit copies it to a blob key (phase 5, a pre-commit
//! hook's `read-chunk`).
//!
//! A staged object has the layout of a blob (header, segments, tags), so [`staged_blob`]
//! describes it as one: the cipher comes from its stored header, the rest from the
//! [`StagedBlob`]. [`super::read_range`] then reads it like any blob, segment by authenticated
//! segment. The value is never stored: it has no row, no references and no wrapped key.

use futures::StreamExt;
use rustdrive_crypto::{CipherKind, Header, MAX_HEADER_LEN};
use rustdrive_domain::{Blob, BlobId, BlobState, Cipher, KekVersion, TenantId, Timestamp};

use super::{StagedBlob, crypto_err};
use crate::error::AppError;
use crate::ports::BlobStore;
use crate::ports::blob_store::ByteRange;

/// The tenant's staged object as a blob to read with [`super::read_range`], with the DEK the
/// upload wrapped under `kek_version`.
pub async fn staged_blob(
    store: &dyn BlobStore,
    tenant: TenantId,
    staged: &StagedBlob,
    kek_version: KekVersion,
) -> Result<Blob, AppError> {
    let header = read_header(store, &staged.key).await?;
    Ok(Blob {
        id: BlobId::from_uuid(uuid::Uuid::nil()),
        tenant,
        locator: None,
        object_key: staged.key.clone(),
        size: staged.plaintext_len,
        refcount: 0,
        wrapped_dek: None,
        kek_version,
        cipher: cipher_of(header.cipher()),
        segment_size: staged.segment_size,
        confidential: false,
        state: BlobState::Active,
        created_at: Timestamp::UNIX_EPOCH,
    })
}

async fn read_header(store: &dyn BlobStore, key: &str) -> Result<Header, AppError> {
    let first = ByteRange {
        start: 0,
        end_inclusive: MAX_HEADER_LEN as u64 - 1,
    };
    let mut body = store.get_range(key, first).await?;
    let mut bytes = Vec::with_capacity(MAX_HEADER_LEN);
    while let Some(chunk) = body.next().await {
        bytes.extend_from_slice(&chunk?);
    }
    Header::decode(&bytes).map_err(crypto_err)
}

/// The tenant cipher a header names (the inverse of [`super::cipher_kind`]).
fn cipher_of(kind: CipherKind) -> Cipher {
    match kind {
        CipherKind::XChaCha20Poly1305 => Cipher::XChaCha20Poly1305,
        CipherKind::Aes256Gcm => Cipher::Aes256Gcm,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use bytes::Bytes;
    use futures::TryStreamExt;

    use super::*;
    use crate::content::{WriteKeys, cipher_kind, encrypt_to_staging, read_range};
    use crate::fakes::FakeBlobStore;

    #[test]
    fn ciphers_map_both_ways() {
        for cipher in [Cipher::XChaCha20Poly1305, Cipher::Aes256Gcm] {
            assert_eq!(cipher_of(cipher_kind(cipher)), cipher);
        }
    }

    #[tokio::test]
    async fn a_staged_object_reads_back_by_range() {
        for kind in [CipherKind::XChaCha20Poly1305, CipherKind::Aes256Gcm] {
            let store = Arc::new(FakeBlobStore::default());
            let dek = WriteKeys::random_dek().unwrap();
            let header = Header::generate(kind, 1)
                .unwrap()
                .with_segment_size(16)
                .unwrap();
            let plain = Bytes::from_static(b"the quick brown fox jumps over the lazy dog");
            let body = Box::pin(futures::stream::iter([Ok(plain.clone())]));
            let staged = encrypt_to_staging(
                store.clone(),
                "staging/t/x".into(),
                &dek,
                header,
                body,
                1024,
            )
            .await
            .unwrap();
            let tenant = TenantId::from_uuid(uuid::Uuid::from_u128(1));

            let blob = staged_blob(&*store, tenant, &staged, KekVersion(1))
                .await
                .unwrap();

            assert_eq!(blob.cipher, cipher_of(kind));
            let read: Vec<Bytes> = read_range(&*store, &blob, &dek, 4..19)
                .await
                .unwrap()
                .try_collect()
                .await
                .unwrap();
            assert_eq!(read.concat(), b"quick brown fox");
        }
    }

    #[tokio::test]
    async fn a_missing_staged_object_is_an_error() {
        let store = FakeBlobStore::default();
        let staged = StagedBlob {
            key: "staging/t/gone".into(),
            hash: rustdrive_crypto::ContentHash::of(b""),
            plaintext_len: 0,
            ciphertext_len: 0,
            segment_size: 16,
        };
        let tenant = TenantId::from_uuid(uuid::Uuid::from_u128(1));
        assert!(
            staged_blob(&store, tenant, &staged, KekVersion(1))
                .await
                .is_err()
        );
    }
}
