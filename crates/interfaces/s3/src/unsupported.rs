//! Operations outside the supported set (task 2.7): bucket policies, ACL writes, object lock,
//! lifecycle, replication, versioning configuration, bucket creation and deletion. The gateway
//! does not override them, so s3s answers `501 NotImplemented`, never a silent success.
//!
//! ACLs sent with a write are refused the same way ([`refuse_acl`]): access comes from Rustdrive
//! grants, so only the canned ACL `private`, which asks for nothing the grants do not already
//! give, is accepted (as a no-op).
//!
//! Owned by W2-S3-WRITE; `tests/write.rs` checks `PutBucketPolicy`,
//! `PutObjectLockConfiguration` and the ACL headers of `PutObject`, `CopyObject` and
//! `CreateMultipartUpload`.

use s3s::dto::ObjectCannedACL;
use s3s::{S3Error, S3ErrorCode, S3Result, s3_error};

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
