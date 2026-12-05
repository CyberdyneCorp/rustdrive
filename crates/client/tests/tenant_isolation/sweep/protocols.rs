//! The phase-4a operations (access keys and S3 bucket aliases) called with tenant A's IDs: a
//! credential or alias rooted at A's folder is refused as not found (decision C16: an
//! unreadable scope root is 404, as any unreadable node), and the listings leak nothing of A.
//!
//! Routes still contract-first stubs until their wave-2 streams land are wrapped in [`stub`],
//! which also accepts 501 `not_implemented`. A stream that implements an operation removes its
//! `stub` wrapper here, so the sweep then holds it to the expectation.

use rustdrive_client::types::PageQuery;
use rustdrive_client::types::access_keys::{AccessKeyKind, CreateAccessKeyRequest};
use rustdrive_client::types::bucket_aliases::CreateBucketAliasRequest;

use super::{Attacker, Case, admin, no_leak, not_found};
use crate::tenant_a::TenantA;

/// A key ID no tenant has issued.
const UNKNOWN_KEY: &str = "RDKAAAAAAAAAAAAAAAAA";

/// A case whose route may still be a 501 stub.
fn stub(mut case: Case) -> Case {
    case.stub = true;
    case
}

impl Attacker {
    pub(super) async fn protocols(&self, a: &TenantA) -> Vec<Case> {
        let c = &self.c;
        let page = PageQuery::default();
        let key = CreateAccessKeyRequest {
            kind: AccessKeyKind::S3,
            label: "probe".into(),
            read_only: false,
            root_id: Some(a.folder),
            expires_at: None,
        };
        let alias = CreateBucketAliasRequest {
            name: "probe-alias".into(),
            folder_id: a.folder,
        };
        vec![
            stub(not_found(
                "createAccessKey",
                "A's folder as scope root",
                c.create_access_key(&key).await,
            )),
            stub(no_leak("listAccessKeys", c.list_access_keys(&page).await)),
            stub(not_found(
                "revokeAccessKey",
                "unknown key",
                c.revoke_access_key(UNKNOWN_KEY).await,
            )),
            stub(admin(no_leak(
                "listBucketAliases",
                c.list_bucket_aliases(&page).await,
            ))),
            stub(admin(not_found(
                "createBucketAlias",
                "A's folder",
                c.create_bucket_alias(&alias).await,
            ))),
            stub(admin(not_found(
                "deleteBucketAlias",
                "unknown alias",
                c.delete_bucket_alias("probe-alias").await,
            ))),
        ]
    }
}
