//! Operations outside the supported set (task 2.7): bucket policies, ACL writes, object lock,
//! lifecycle, replication, versioning configuration, bucket creation and deletion. The gateway
//! does not override them, so s3s answers `501 NotImplemented`, never a silent success.
//!
//! ACLs sent with a write are refused the same way ([`refuse_acl`]): access comes from Rustdrive
//! grants, so only the canned ACL `private`, which asks for nothing the grants do not already
//! give, is accepted (as a no-op).
//!
//! So are the parts of object lock and versioning that arrive with a supported operation
//! ([`refuse_object_lock`], [`refuse_bypass`], [`refuse_version`]; retention R20): a client that
//! asks for a lock, or deletes one version, must not believe it got what it asked for. What an
//! organization must keep is kept by its legal holds and policies, which S3 does not show.
//!
//! Owned by W2-S3-WRITE; `tests/write.rs` checks `PutBucketPolicy`,
//! `PutObjectLockConfiguration` and the ACL headers of `PutObject`, `CopyObject` and
//! `CreateMultipartUpload`.

use s3s::dto::ObjectCannedACL;
use s3s::{S3Error, S3ErrorCode, S3Request, S3Result, s3_error};

/// `501 NotImplemented` for `operation`, used by the supported operations whose bodies have not
/// landed yet.
pub fn not_implemented(operation: &'static str) -> S3Error {
    S3Error::with_message(
        S3ErrorCode::NotImplemented,
        format!("{operation} is not implemented in this build"),
    )
}

/// The ACL a write asked for: its `x-amz-acl` header and its four `x-amz-grant-*` headers
/// (`full-control`, `read`, `read-acp`, `write-acp`).
#[derive(Debug, Clone, Copy)]
pub struct RequestedAcl<'a> {
    pub canned: Option<&'a ObjectCannedACL>,
    pub grants: [Option<&'a String>; 4],
}

/// The [`RequestedAcl`] of an s3s write input: `PutObjectInput`, `CopyObjectInput` and
/// `CreateMultipartUploadInput` name the headers' fields alike.
macro_rules! requested_acl {
    ($input:expr) => {
        $crate::unsupported::RequestedAcl {
            canned: $input.acl.as_ref(),
            grants: [
                $input.grant_full_control.as_ref(),
                $input.grant_read.as_ref(),
                $input.grant_read_acp.as_ref(),
                $input.grant_write_acp.as_ref(),
            ],
        }
    };
}
pub(crate) use requested_acl;

/// `501 NotImplemented` when `acl` asks for more than the canned ACL `private`: any other
/// canned ACL, or any `x-amz-grant-*` header. A client is never left believing an object is
/// public, or shared with someone, when it is not.
pub fn refuse_acl(acl: RequestedAcl<'_>) -> S3Result<()> {
    let canned = acl.canned.map(ObjectCannedACL::as_str);
    if canned.is_some_and(|c| c != ObjectCannedACL::PRIVATE) {
        return Err(s3_error!(
            NotImplemented,
            "ACLs are not supported, access comes from Rustdrive grants: x-amz-acl may only be private"
        ));
    }
    if acl.grants.iter().any(Option::is_some) {
        return Err(s3_error!(
            NotImplemented,
            "ACLs are not supported, access comes from Rustdrive grants: no x-amz-grant-* headers"
        ));
    }
    Ok(())
}

/// The headers that lock an object: mode, retain-until date and legal hold.
const OBJECT_LOCK: &str = "x-amz-object-lock-";
/// The header that deletes despite a governance lock, whatever its value.
const BYPASS: &str = "x-amz-bypass-governance-retention";

/// Whether the s3s input of a write names an object lock, from a header or from the field of a
/// browser form (`PostObject`).
macro_rules! names_object_lock {
    ($input:expr) => {
        $input.object_lock_mode.is_some()
            || $input.object_lock_retain_until_date.is_some()
            || $input.object_lock_legal_hold_status.is_some()
    };
}
pub(crate) use names_object_lock;

/// `501 NotImplemented` when the write asks for an object lock: `named` in its input
/// ([`names_object_lock`]), or with any other `x-amz-object-lock-*` header.
pub fn refuse_object_lock<T>(req: &S3Request<T>, named: bool) -> S3Result<()> {
    if named || carries(req, OBJECT_LOCK) {
        return Err(s3_error!(
            NotImplemented,
            "object lock is not supported: no x-amz-object-lock-* headers"
        ));
    }
    Ok(())
}

/// `501 NotImplemented` when the delete asks to bypass a governance lock.
pub fn refuse_bypass<T>(req: &S3Request<T>) -> S3Result<()> {
    if carries(req, BYPASS) {
        return Err(s3_error!(
            NotImplemented,
            "object lock is not supported: no x-amz-bypass-governance-retention header"
        ));
    }
    Ok(())
}

/// `501 NotImplemented` when a delete names a version, except `null`, which is how S3 names
/// the object of a bucket without versioning.
pub fn refuse_version(version_id: Option<&str>) -> S3Result<()> {
    if version_id.is_some_and(|id| id != "null") {
        return Err(s3_error!(
            NotImplemented,
            "versions are not deleted over S3: no versionId other than null"
        ));
    }
    Ok(())
}

/// Whether a header of the request starts with `prefix`, or a query parameter does: SDKs move
/// `x-amz-*` headers into the query of a presigned URL.
fn carries<T>(req: &S3Request<T>, prefix: &str) -> bool {
    let matches = |name: &str| name.to_ascii_lowercase().starts_with(prefix);
    let query = req.uri.query().unwrap_or_default();
    let mut parameters = query.split('&').filter_map(|pair| pair.split('=').next());
    req.headers.keys().any(|name| matches(name.as_str())) || parameters.any(matches)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acl<'a>(canned: Option<&'a ObjectCannedACL>, grant: Option<&'a String>) -> RequestedAcl<'a> {
        RequestedAcl {
            canned,
            grants: [None, grant, None, None],
        }
    }

    #[test]
    fn only_the_null_version_may_be_named() {
        assert!(refuse_version(None).is_ok());
        assert!(refuse_version(Some("null")).is_ok());
        for named in ["", "v1", "NULL"] {
            let code = refuse_version(Some(named)).err().map(|e| e.code().clone());
            assert_eq!(code, Some(S3ErrorCode::NotImplemented), "{named:?}");
        }
    }

    #[test]
    fn only_no_acl_or_the_private_canned_acl_passes() {
        let private = ObjectCannedACL::from_static(ObjectCannedACL::PRIVATE);
        let public = ObjectCannedACL::from_static(ObjectCannedACL::PUBLIC_READ);
        let grant = "uri=\"http://acs.amazonaws.com/groups/global/AllUsers\"".to_owned();
        assert!(refuse_acl(acl(None, None)).is_ok());
        assert!(refuse_acl(acl(Some(&private), None)).is_ok());
        let refused = [
            acl(Some(&public), None),
            acl(None, Some(&grant)),
            acl(Some(&private), Some(&grant)),
        ];
        for requested in refused {
            let code = refuse_acl(requested).err().map(|e| e.code().clone());
            assert_eq!(code, Some(S3ErrorCode::NotImplemented), "{requested:?}");
        }
    }
}
