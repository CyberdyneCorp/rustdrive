//! IPFS pins of file versions (phase 6, decisions C2, C3, C5 and C6). W2-IPFS-PIN implements
//! every module; W1-CORE owns this file.
//!
//! - [`pin`]: `POST /v1/files/{fileId}/ipfs/pin` and the `ipfs.pin` job (stream the
//!   ciphertext, compute the CID locally, compare, pin, record, emit `ipfs.pinned`).
//! - [`unpin`]: `DELETE /v1/files/{fileId}/ipfs/pin` and the `ipfs.unpin` job, which releases
//!   the node's pin only when no live record of the tenant names the CID.
//! - [`status`]: `GET /v1/files/{fileId}/storage`, with `shredded` derived from the blob.
//! - [`remote`]: the tenant's remote Pinning Service API settings and submissions.
//! - [`sweep`]: the `ipfs.orphan_sweep` singleton.

pub mod pin;
pub mod remote;
pub mod status;
pub mod sweep;
pub mod unpin;
