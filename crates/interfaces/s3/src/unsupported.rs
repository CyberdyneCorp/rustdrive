//! Operations outside the supported set (task 2.7): bucket policies, ACL writes, object lock,
//! lifecycle, replication, versioning configuration, bucket creation and deletion. The gateway
//! does not override them, so s3s answers `501 NotImplemented`, never a silent success.
//!
//! Owned by W2-S3-WRITE; `tests/write.rs` checks `PutBucketPolicy` and
//! `PutObjectLockConfiguration`.

use s3s::{S3Error, S3ErrorCode};

/// `501 NotImplemented` for `operation`, used by the supported operations whose bodies have not
/// landed yet.
pub fn not_implemented(operation: &'static str) -> S3Error {
    S3Error::with_message(
        S3ErrorCode::NotImplemented,
        format!("{operation} is not implemented in this build"),
    )
}
