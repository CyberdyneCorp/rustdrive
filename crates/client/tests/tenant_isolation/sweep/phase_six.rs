//! The phase-6 operations called with tenant A's IDs: A's file and folder are not found
//! (decision C3: an unreadable node is 404), and the listings and tenant settings describe the
//! outsider's own tenant only.
//!
//! Every operation is a contract-first stub until its wave-2 stream lands, so each case is
//! wrapped in [`stub`], which also accepts 501 `not_implemented`. The stream that implements
//! an operation (W2-IPFS-PIN, W2-ARCHIVE, W2-ANCHOR, W2-SITES-CORE) removes its `stub` wrapper
//! here. Pins, archives and publishes need a permission members do not hold by default, so an
//! outsider without it may get 403 `forbidden` first ([`permission`]).

use rustdrive_client::types::PageQuery;
use rustdrive_client::types::anchoring::PutAnchoring;
use rustdrive_client::types::sites::{PublishSiteRequest, SiteTarget};
use rustdrive_client::types::storage::{ArchiveMode, ArchiveRequest, PutRemotePinning};

use super::{Attacker, Case, admin, no_leak, not_found};
use crate::tenant_a::TenantA;

/// A case whose route may still be a 501 stub.
fn stub(mut case: Case) -> Case {
    case.stub = true;
    case
}

/// A case needing `drive.storage.pin_ipfs`, `drive.storage.arweave_upload` or
/// `drive.site.publish`: 403 `forbidden`, answered before any lookup, is accepted too.
fn permission(mut case: Case) -> Case {
    case.permission = true;
    case
}

impl Attacker {
    pub(super) async fn phase_six(&self, a: &TenantA) -> Vec<Case> {
        let mut cases = self.storage_cases(a).await;
        cases.extend(self.site_cases(a).await);
        cases.extend(self.settings_cases().await);
        cases
    }

    async fn storage_cases(&self, a: &TenantA) -> Vec<Case> {
        let c = &self.c;
        let estimate = ArchiveRequest {
            mode: ArchiveMode::Anchor,
            confirmation_token: None,
        };
        vec![
            stub(permission(not_found(
                "pinFile",
                "A's file",
                c.pin_file(a.file).await,
            ))),
            stub(permission(not_found(
                "unpinFile",
                "A's file",
                c.unpin_file(a.file).await,
            ))),
            stub(not_found(
                "getFileStorage",
                "A's file",
                c.get_file_storage(a.file).await,
            )),
            stub(permission(not_found(
                "archiveFile",
                "A's file",
                c.archive_file(a.file, &estimate).await,
            ))),
        ]
    }

    async fn site_cases(&self, a: &TenantA) -> Vec<Case> {
        let c = &self.c;
        let publish = PublishSiteRequest {
            target: SiteTarget::Rustdrive,
            slug: "probe-site".into(),
            custom_domain: None,
            spa_fallback: false,
            listings: false,
            csp: None,
            arns_name: None,
            confirmation_token: None,
        };
        vec![
            stub(permission(not_found(
                "publishSite",
                "A's folder",
                c.publish_site(a.folder, &publish).await,
            ))),
            stub(not_found(
                "getFolderSite",
                "A's folder",
                c.get_folder_site(a.folder).await,
            )),
            stub(permission(not_found(
                "unpublishSite",
                "A's folder",
                c.unpublish_site(a.folder).await,
            ))),
            stub(no_leak(
                "listSites",
                c.list_sites(&PageQuery::default()).await,
            )),
        ]
    }

    async fn settings_cases(&self) -> Vec<Case> {
        let c = &self.c;
        let page = PageQuery::default();
        let remote = PutRemotePinning {
            endpoint: "https://pins.example.com".into(),
            token: Some("probe".into()),
            enabled: false,
        };
        let anchoring = PutAnchoring {
            enabled: false,
            interval_minutes: 60,
        };
        vec![
            stub(admin(no_leak(
                "getRemotePinning",
                c.get_remote_pinning().await,
            ))),
            stub(admin(no_leak(
                "putRemotePinning",
                c.put_remote_pinning(&remote).await,
            ))),
            stub(admin(no_leak("getCredits", c.get_credits(&page).await))),
            stub(admin(no_leak(
                "getAuditAnchoring",
                c.get_audit_anchoring(&page).await,
            ))),
            stub(admin(no_leak(
                "putAuditAnchoring",
                c.put_audit_anchoring(&anchoring).await,
            ))),
        ]
    }
}
