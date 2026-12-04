//! A resumable upload's sealed state: what the next chunk or the commit needs and the
//! database must not hold in the clear (`uploads.sealed_state`).
//!
//! Sealed under the tenant KEK the upload's DEK is wrapped with, never under the DEK itself
//! (its nonce space belongs to the blob's segments), and bound to the tenant, the upload and
//! the KEK version, so state cannot be moved from one upload to another.

use rustdrive_crypto::Kek;
use rustdrive_domain::Upload;

use crate::content::{ContentHash, cipher_kind};
use crate::error::AppError;
use crate::ports::TenantRepo;
use crate::usecases::Services;

const LABEL: &[u8] = b"rustdrive/v1/upload-state/";
const PROGRESS: u8 = 1;
const STAGED: u8 = 2;

/// What a resumable upload keeps between requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Saved {
    /// Nothing stored yet: the first chunk starts the blob.
    Fresh,
    /// Some chunks stored: the encryptor and SHA-256 checkpoints to continue from.
    Progress { encryptor: Vec<u8>, hash: Vec<u8> },
    /// Every byte stored in the staging object, which awaits the commit.
    Staged {
        hash: ContentHash,
        ciphertext_len: u64,
        segment_size: u32,
    },
}

impl Saved {
    fn encode(&self) -> Vec<u8> {
        match self {
            Saved::Fresh => Vec::new(),
            Saved::Progress { encryptor, hash } => {
                let len = u32::try_from(encryptor.len()).unwrap_or(u32::MAX);
                [&[PROGRESS][..], &len.to_be_bytes(), encryptor, hash].concat()
            }
            Saved::Staged {
                hash,
                ciphertext_len,
                segment_size,
            } => [
                &[STAGED][..],
                hash.as_bytes(),
                &ciphertext_len.to_be_bytes(),
                &segment_size.to_be_bytes(),
            ]
            .concat(),
        }
    }

    fn decode(bytes: &[u8]) -> Option<Saved> {
        match bytes {
            [] => Some(Saved::Fresh),
            [PROGRESS, rest @ ..] => {
                let (len, rest) = rest.split_first_chunk::<4>()?;
                let len = usize::try_from(u32::from_be_bytes(*len)).ok()?;
                let (encryptor, hash) = rest.split_at_checked(len)?;
                Some(Saved::Progress {
                    encryptor: encryptor.to_vec(),
                    hash: hash.to_vec(),
                })
            }
            [STAGED, rest @ ..] => {
                let (hash, rest) = rest.split_first_chunk::<32>()?;
                let (len, rest) = rest.split_first_chunk::<8>()?;
                let segment_size = <[u8; 4]>::try_from(rest).ok()?;
                Some(Saved::Staged {
                    hash: ContentHash::from_bytes(*hash),
                    ciphertext_len: u64::from_be_bytes(*len),
                    segment_size: u32::from_be_bytes(segment_size),
                })
            }
            _ => None,
        }
    }
}

/// The KEK that seals `upload`'s state: the version its DEK is wrapped with.
pub(super) async fn sealing_kek(
    s: &Services,
    tenants: &mut dyn TenantRepo,
    upload: &Upload,
) -> Result<std::sync::Arc<Kek>, AppError> {
    let row = tenants
        .kek(upload.tenant, upload.kek_version)
        .await?
        .ok_or_else(|| AppError::internal("an upload's KEK version is missing"))?;
    s.keys.kek(&row).await
}

/// Seals `saved` for `upload`. Nothing to seal is stored as no bytes.
pub(super) fn seal(kek: &Kek, upload: &Upload, saved: &Saved) -> Result<Vec<u8>, AppError> {
    if *saved == Saved::Fresh {
        return Ok(Vec::new());
    }
    let cipher = cipher_kind(upload.cipher);
    kek.seal(cipher, &saved.encode(), &context(upload))
        .map_err(crate::content::crypto_err)
}

/// Opens `upload.sealed_state`; `integrity` if it was altered or belongs to another upload.
pub(super) fn open(kek: &Kek, upload: &Upload) -> Result<Saved, AppError> {
    if upload.sealed_state.is_empty() {
        return Ok(Saved::Fresh);
    }
    let plain = kek
        .open(&upload.sealed_state, &context(upload))
        .map_err(crate::content::crypto_err)?;
    Saved::decode(&plain).ok_or_else(|| AppError::internal("an upload's sealed state is malformed"))
}

fn context(upload: &Upload) -> Vec<u8> {
    [
        LABEL,
        upload.tenant.as_uuid().as_bytes(),
        upload.id.as_uuid().as_bytes(),
        &upload.kek_version.0.to_be_bytes(),
    ]
    .concat()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;
    use rustdrive_domain::{
        Cipher, KekVersion, NodeId, SubjectId, TenantId, UploadId, UploadState, UploadTarget,
    };
    use uuid::Uuid;

    fn upload(id: u128) -> Upload {
        let at = time::macros::datetime!(2026-12-04 12:00 UTC);
        Upload {
            id: UploadId::from_uuid(Uuid::from_u128(id)),
            tenant: TenantId::from_uuid(Uuid::from_u128(9)),
            created_by: SubjectId::new("alice"),
            target: UploadTarget::NewVersion {
                file: NodeId::from_uuid(Uuid::from_u128(3)),
            },
            mime_type: "text/plain".into(),
            length: 10,
            offset: 0,
            staging_key: "staging/x/y".into(),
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

    fn samples() -> [Saved; 3] {
        [
            Saved::Fresh,
            Saved::Progress {
                encryptor: vec![1, 2, 3],
                hash: vec![4; 41],
            },
            Saved::Staged {
                hash: ContentHash::of(b"x"),
                ciphertext_len: 5 << 30,
                segment_size: 1 << 20,
            },
        ]
    }

    #[test]
    fn every_state_round_trips_through_its_seal() {
        let kek = Kek::from_bytes([7; 32]);
        let mut up = upload(1);
        for saved in samples() {
            up.sealed_state = seal(&kek, &up, &saved).unwrap();
            assert_eq!(open(&kek, &up).unwrap(), saved);
        }
    }

    #[test]
    fn sealed_state_is_bound_to_its_upload_and_kek() {
        let kek = Kek::from_bytes([7; 32]);
        let mut first = upload(1);
        first.sealed_state = seal(&kek, &first, &samples()[1]).unwrap();

        let mut other = upload(2);
        other.sealed_state.clone_from(&first.sealed_state);
        assert_eq!(open(&kek, &other).unwrap_err().code(), ErrorCode::Integrity);

        let wrong = Kek::from_bytes([8; 32]);
        assert_eq!(
            open(&wrong, &first).unwrap_err().code(),
            ErrorCode::Integrity
        );
    }

    #[test]
    fn malformed_plaintext_is_refused() {
        for bad in [
            &[9][..],
            &[PROGRESS, 0, 0],
            &[PROGRESS, 0, 0, 0, 9],
            &[STAGED, 1],
        ] {
            assert_eq!(Saved::decode(bad), None, "{bad:?}");
        }
    }
}
