//! The grant, shared-with-me, caller (`getMe`) and group operations, called through the client with tenant A's
//! IDs: A's file and group are not found, and the listings leak nothing of A. (Every phase-2
//! stream has landed, so no operation is a pending stub any more; links and file requests have
//! their own modules.)

use rustdrive_client::types::PageQuery;
use rustdrive_client::types::sharing::{
    CreateGroupRequest, CreatePermissionRequest, ShareRole, Subject, SubjectType,
    TransferOwnershipRequest, UpdatePermissionRequest,
};
use uuid::Uuid;

use super::{Attacker, Case, admin, no_leak, not_found};
use crate::tenant_a::TenantA;

impl Attacker {
    pub(super) async fn pending(&self, a: &TenantA) -> Vec<Case> {
        let mut cases = self.pending_sharing(a).await;
        cases.extend(self.pending_groups(a).await);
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
            not_found(
                "listPermissions",
                "A's file",
                c.list_permissions(a.file, &page).await,
            ),
            not_found(
                "createPermission",
                "A's file",
                c.create_permission(a.file, &to_self).await,
            ),
            not_found(
                "updatePermission",
                "A's file",
                c.update_permission(a.file, grant, &owner).await,
            ),
            not_found(
                "deletePermission",
                "A's file",
                c.delete_permission(a.file, grant).await,
            ),
            not_found(
                "transferOwnership",
                "A's file",
                c.transfer_ownership(a.file, &transfer).await,
            ),
            no_leak("listSharedWithMe", c.list_shared_with_me(&page).await),
            // The caller's own tenant ID is A's for mallory, so it is left out; everything
            // else must describe the caller alone.
            no_leak(
                "getMe",
                c.get_me()
                    .await
                    .map(|me| (me.subject, me.roles, me.permissions, me.scopes)),
            ),
        ]
    }

    async fn pending_groups(&self, a: &TenantA) -> Vec<Case> {
        let c = &self.c;
        let page = PageQuery::default();
        let group = a.group;
        let probe = CreateGroupRequest {
            name: "probe".into(),
        };
        vec![
            admin(no_leak("listGroups", c.list_groups(&page).await)),
            admin(no_leak("createGroup", c.create_group(&probe).await)),
            admin(not_found(
                "deleteGroup",
                "A's group",
                c.delete_group(group).await,
            )),
            admin(not_found(
                "listGroupMembers",
                "A's group",
                c.list_group_members(group, &page).await,
            )),
            admin(not_found(
                "putGroupMember",
                "A's group",
                c.put_group_member(group, self.subject).await,
            )),
            admin(not_found(
                "removeGroupMember",
                "A's group",
                c.remove_group_member(group, self.subject).await,
            )),
        ]
    }
}
