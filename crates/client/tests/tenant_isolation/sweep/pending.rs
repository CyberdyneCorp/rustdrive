//! The phase-2 operations that are still contract stubs, called through the client with tenant
//! A's IDs. Each answers [`Expect::Pending`] until its stream lands; that stream replaces
//! `pending` with the real expectation (`not_found` for A's nodes, links, requests and groups;
//! `no_leak` for `listSharedWithMe` and `listGroups`).

use std::fmt::Debug;

use rustdrive_client::Result;
use rustdrive_client::types::PageQuery;
use rustdrive_client::types::file_requests::{
    CreateFileRequestRequest, RequestUploadQuery, UpdateFileRequestRequest,
};
use rustdrive_client::types::links::{
    CreateLinkRequest, LinkRole, PublicContentQuery, PublicShareQuery,
};
use rustdrive_client::types::sharing::{
    CreateGroupRequest, CreatePermissionRequest, ShareRole, Subject, SubjectType,
    TransferOwnershipRequest, UpdatePermissionRequest,
};
use uuid::Uuid;

use super::{Attacker, Case, Expect, admin, case};
use crate::tenant_a::TenantA;

/// A well-formed public token that resolves to nothing (32 bytes, base64url).
const UNKNOWN_TOKEN: &str = "KioqKioqKioqKioqKioqKioqKioqKioqKioqKioqKio";

fn pending<T: Debug>(operation: &'static str, result: Result<T>) -> Case {
    case(operation, "pending stub", Expect::Pending, result)
}

impl Attacker {
    pub(super) async fn pending(&self, a: &TenantA) -> Vec<Case> {
        let mut cases = self.pending_sharing(a).await;
        cases.extend(self.pending_links(a).await);
        cases.extend(self.pending_requests(a).await);
        cases.extend(self.pending_groups().await);
        cases
    }

    async fn pending_sharing(&self, a: &TenantA) -> Vec<Case> {
        let c = &self.c;
        let page = PageQuery::default();
        let grant = Uuid::now_v7();
        let to_self = CreatePermissionRequest {
            subject: Subject {
                kind: SubjectType::User,
                id: self.subject.to_owned(),
            },
            role: ShareRole::Owner,
        };
        let owner = UpdatePermissionRequest {
            role: ShareRole::Owner,
        };
        let transfer = TransferOwnershipRequest {
            new_owner: self.subject.to_owned(),
            previous_owner_role: None,
        };
        vec![
            pending("listPermissions", c.list_permissions(a.file, &page).await),
            pending(
                "createPermission",
                c.create_permission(a.file, &to_self).await,
            ),
            pending(
                "updatePermission",
                c.update_permission(a.file, grant, &owner).await,
            ),
            pending("deletePermission", c.delete_permission(a.file, grant).await),
            pending(
                "transferOwnership",
                c.transfer_ownership(a.file, &transfer).await,
            ),
            pending("listSharedWithMe", c.list_shared_with_me(&page).await),
        ]
    }

    async fn pending_links(&self, a: &TenantA) -> Vec<Case> {
        let c = &self.c;
        let edit = CreateLinkRequest {
            role: LinkRole::Edit,
            expires_at: None,
            password: None,
            max_downloads: None,
        };
        let download = c
            .download_link_content(UNKNOWN_TOKEN, None, &PublicContentQuery::default())
            .await;
        vec![
            pending(
                "listLinks",
                c.list_links(a.file, &PageQuery::default()).await,
            ),
            pending("createLink", c.create_link(a.file, &edit).await),
            pending("revokeLink", c.revoke_link(Uuid::now_v7()).await),
            pending(
                "openLink",
                c.open_link(UNKNOWN_TOKEN, None, &PublicShareQuery::default())
                    .await,
            ),
            pending("downloadLinkContent", download.map(drop)),
        ]
    }

    async fn pending_requests(&self, a: &TenantA) -> Vec<Case> {
        let c = &self.c;
        let request = Uuid::now_v7();
        let probe = CreateFileRequestRequest {
            title: "probe".into(),
            ..CreateFileRequestRequest::default()
        };
        let upload = RequestUploadQuery {
            name: "probe.txt".into(),
            uploader_name: Some("x".into()),
        };
        vec![
            pending(
                "listFileRequests",
                c.list_file_requests(a.folder, &PageQuery::default()).await,
            ),
            pending(
                "createFileRequest",
                c.create_file_request(a.folder, &probe).await,
            ),
            pending(
                "updateFileRequest",
                c.update_file_request(request, &UpdateFileRequestRequest::default())
                    .await,
            ),
            pending("deleteFileRequest", c.delete_file_request(request).await),
            pending("openFileRequest", c.open_file_request(UNKNOWN_TOKEN).await),
            pending(
                "uploadToFileRequest",
                c.upload_to_file_request(UNKNOWN_TOKEN, &upload, "probe")
                    .await,
            ),
        ]
    }

    async fn pending_groups(&self) -> Vec<Case> {
        let c = &self.c;
        let page = PageQuery::default();
        let group = Uuid::now_v7();
        let probe = CreateGroupRequest {
            name: "probe".into(),
        };
        vec![
            admin(pending("listGroups", c.list_groups(&page).await)),
            admin(pending("createGroup", c.create_group(&probe).await)),
            admin(pending("deleteGroup", c.delete_group(group).await)),
            admin(pending(
                "listGroupMembers",
                c.list_group_members(group, &page).await,
            )),
            admin(pending(
                "putGroupMember",
                c.put_group_member(group, self.subject).await,
            )),
            admin(pending(
                "removeGroupMember",
                c.remove_group_member(group, self.subject).await,
            )),
        ]
    }
}
