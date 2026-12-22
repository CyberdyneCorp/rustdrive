//! The content pipeline shared by upload, download, copy, versions and keys.
//!
//! Nothing here touches the database except through the repositories it is handed, and nothing
//! here decides policy (dedup, confidential folders, quotas): the use cases do; the version
//! accounting only applies the [`crate::quota`] rules the use case picks. This module only
//! turns plaintext into stored ciphertext and back, with the tenant's keys.
//!
//! | Piece | What it does |
//! | --- | --- |
//! | [`ContentKeys`] | Unwraps tenant secrets and KEKs through the [`Kms`](crate::ports::Kms) port, caches them per tenant, and wraps/unwraps DEKs under the KEK |
//! | [`WriteKeys`] | One tenant's keys for writing: locator, object key, staging key, convergent or random DEK, wrapped DEK, blob header |
//! | [`naming`] | Object-key and staging-key conventions (decision A8) |
//! | [`StagingWriter`], [`encrypt_to_staging`] | Streams plaintext → segmented AEAD → a multipart upload, with bounded memory; resumable across requests and nodes |
//! | [`read_range`], [`read_plan`] | Plaintext range → ciphertext segments → verified plaintext stream that fails on any integrity error |
//! | [`RangeSpec`] | HTTP-style byte ranges (`a-b`, `a-`, `-n`) resolved against a blob's plaintext size, with 416 |
//! | [`reference_version`], [`release_versions`] | A version's blob reference and its bytes in the usage counters, changed together (quotas Q9) |
//! | [`reference_thumbnail`], [`drop_thumbnails`] | A thumbnail's one reference to its picture, and the one function that ends thumbnails (thumbnails TH7, TH8) |
//! | [`reference_insight`], [`drop_insights`] | The same for the document of AI insights (AI pipeline AI8, AI10) |
//! | [`drop_derived`] | Ends everything made from a content; called by whatever ends the content |
//! | [`put_small`], [`read_whole`] | Content held whole in memory (a thumbnail, insights): one `put`, no staging |
//! | [`read_text`] | The beginning of a UTF-8 text file, for the model gateway (AI pipeline AI6) |
//! | [`gc`] | Blob GC: collects unreferenced blobs after a grace period and reconciles the store with the rows (phase 7) |
//!
//! # Keys
//!
//! - Locator = `HMAC(locator secret, "rustdrive/v1/locator" ‖ SHA-256(plaintext))`, object name =
//!   `HMAC(object secret, "rustdrive/v1/object-name" ‖ SHA-256(plaintext))`: distinct HMACs under
//!   distinct tenant secrets (A8). The convergent DEK is derived from a third secret, the
//!   convergence secret.
//! - DEKs are wrapped under the tenant's active KEK with the associated data
//!   `"rustdrive/v1/tenant/" ‖ tenant id ‖ KEK version`, so a wrapped DEK cannot be replayed
//!   into another tenant or under another KEK version.
//! - The KEK version that unwraps a DEK is the one stored next to it (`blobs.kek_version`),
//!   never the informational version in the blob header.
//!
//! # Cache and rotation
//!
//! Unwrapped tenant secrets and KEKs are cached in memory (bounded, with a time-to-live), keyed
//! by tenant and slot and checked against the wrapped bytes they came from. Which KEK is active,
//! and whether a KEK or blob was destroyed, is always read from the database, never from the
//! cache: a rotation or shred on another node takes effect at once. The node that rotates or
//! shreds calls [`ContentKeys::invalidate`] to drop the old plaintext keys from its memory.
//! Elsewhere an old key is removed (and zeroized) when a lookup finds it expired or stale, or
//! when caching another key prunes expired entries; an idle node can hold it past the TTL.
//!
//! # Object keys
//!
//! - Blob: `t/{tenant short id}/{object name}`. Uploads name their own copy after their
//!   staging token ([`naming::upload_blob_key`], `u{token}`), so the copy needs no lock and runs
//!   before the commit transaction; older convergent blobs use the keyed object name.
//! - Staging: `staging/{tenant short id}/{token}` (an upload ID, or random for simple uploads).
//!   A staging object is never referenced by a blob row: on commit it is promoted to its blob
//!   key with a server-side copy ([`promote_staged`], streamed in parts above
//!   [`MAX_SINGLE_COPY`]) or discarded ([`discard_staged`]) when the locator already exists.

mod accounting;
pub mod gc;
mod keys;
mod model_text;
pub mod naming;
mod read;
mod small;
mod staged_read;
mod staging;

#[cfg(test)]
mod tests;

pub use accounting::{
    Charge, drop_derived, drop_insights, drop_thumbnails, reference_insight, reference_thumbnail,
    reference_version, release_versions,
};
pub(crate) use keys::content_destroyed;
pub use keys::{ContentKeys, DEFAULT_KEY_TTL, WriteKeys, cipher_kind};
pub use model_text::{TextExcerpt, TextReading, read_text};
pub use read::{PlainStream, RangeSpec, read_plan, read_range};
pub use small::{put_small, read_whole};
pub use staged_read::staged_blob;
pub use staging::{
    MAX_SINGLE_COPY, MIN_PART_SIZE, StagedBlob, StagedParts, StagingCheckpoint, StagingWriter,
    complete_parts, copy_staged, discard_staged, encrypt_to_staging, promote_staged,
};

/// Re-exported so callers need not depend on the crypto crate for the values they pass around.
pub use rustdrive_crypto::{ContentHash, Dek, Header, Layout, SegmentSpan};

use rustdrive_crypto::CryptoError;

use crate::error::{AppError, ErrorCode};

/// Maps a crypto failure to the error a client sees. Anything that means "the stored bytes or
/// keys do not verify" is `integrity`; misuse is `internal`.
pub(crate) fn crypto_err(err: CryptoError) -> AppError {
    match err {
        CryptoError::Integrity
        | CryptoError::MalformedHeader(_)
        | CryptoError::UnsupportedVersion(_)
        | CryptoError::UnknownCipher(_)
        | CryptoError::InvalidSegmentSize(_)
        | CryptoError::MalformedWrappedKey => AppError::new(
            ErrorCode::Integrity,
            "stored content failed integrity checks",
        ),
        CryptoError::OffsetMismatch { .. } => AppError::new(
            ErrorCode::OffsetMismatch,
            "the offset does not match the stored state",
        ),
        CryptoError::UnalignedCheckpoint { .. } => {
            AppError::invalid("a chunk that does not end the upload must end on a segment boundary")
        }
        CryptoError::RangeNotSatisfiable | CryptoError::EmptyRange => {
            AppError::new(ErrorCode::RangeNotSatisfiable, "range not satisfiable")
        }
        other => AppError::internal(other),
    }
}
