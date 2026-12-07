//! Arweave archives of file versions (phase 6, decisions C10, C12 and C20). W2-ARCHIVE
//! implements every module; W1-CORE owns this file.
//!
//! - [`archive`]: `POST /v1/files/{fileId}/arweave`: the estimate with a confirmation token,
//!   then the confirmed archive that reserves credits and enqueues `arweave.upload`.
//! - [`upload`]: the `arweave.upload` job (ciphertext items, or anchor-only proofs).
//! - [`poll`]: the `arweave.poll` job: confirmations, settlement, failure and refund.
//! - [`reconcile`]: the `arweave.reconcile` singleton: archives whose job died are failed and
//!   refunded (`pending`) or polled again (`submitted`).
//! - [`anchor_file`]: the anchor-only proof `{sha256, size, mimeType, at}`; with
//!   `sites/build.rs`, the only publishing file allowed to open the decrypting reader, and only
//!   to hash (decision C27).

pub mod anchor_file;
pub mod archive;
pub mod poll;
pub mod reconcile;
pub mod upload;

#[cfg(test)]
mod tests;
