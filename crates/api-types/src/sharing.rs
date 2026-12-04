//! Sharing: grants on files and folders, ownership transfer, shared-with-me
//! (`/v1/files/{fileId}/permissions`, `/v1/shared-with-me`) and groups (`/v1/admin/groups`).

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::files::File;

/// The kind of subject a node is shared with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SubjectType {
    User,
    Group,
    /// The whole organization (tenant).
    Org,
}

/// Who a grant is for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Subject {
    #[serde(rename = "type")]
    pub kind: SubjectType,
    /// A user's identity-provider subject, a group's UUID, or the organization's ID.
    pub id: String,
}

/// A grant's role. Users can hold any role; groups `viewer` or `editor`; the organization
/// `viewer` only (422 `invalid_role_for_subject` otherwise).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ShareRole {
    /// Read.
    Viewer,
    /// Read and comment.
    Commenter,
    /// Read, comment and write.
    Editor,
    /// Everything, including sharing and permanent delete.
    Owner,
}

/// A grant on a node, direct or inherited from an ancestor folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Permission {
    pub id: Uuid,
    pub subject: Subject,
    pub role: ShareRole,
    /// The ancestor folder the grant is made on; absent for a direct grant. Inherited grants
    /// are changed or revoked on that folder (409 here).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_from: Option<Uuid>,
    pub granted_by: String,
    #[serde(with = "time::serde::rfc3339")]
    pub granted_at: OffsetDateTime,
}

/// `GET /v1/files/{fileId}/permissions`: direct grants first, then inherited ones from the
/// nearest ancestor up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PermissionList {
    pub permissions: Vec<Permission>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

/// `POST /v1/files/{fileId}/permissions`: grant a role (needs `manage`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreatePermissionRequest {
    pub subject: Subject,
    pub role: ShareRole,
}

/// `PATCH /v1/files/{fileId}/permissions/{permissionId}`: change a direct grant's role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpdatePermissionRequest {
    pub role: ShareRole,
}

/// `POST /v1/files/{fileId}/transfer-ownership`: make another user of the tenant the owner
/// (personal drives only; owner only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TransferOwnershipRequest {
    /// The new owner's identity-provider subject.
    pub new_owner: String,
    /// The previous owner's role afterwards; `editor` when absent. `owner` is not allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_owner_role: Option<ShareRole>,
}

/// A node shared with the caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SharedItem {
    pub file: File,
    /// The caller's role through this share.
    pub role: ShareRole,
    /// Through whom: the caller directly, a group, or the organization.
    pub via: SubjectType,
    /// Who shared it; absent for group and organization shares found through the graph.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_by: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub shared_at: OffsetDateTime,
}

/// `GET /v1/shared-with-me`, newest share first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SharedWithMeList {
    pub items: Vec<SharedItem>,
    /// Group and organization shares were cut at 10,000 candidates.
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

/// A group of users of the tenant (decision B5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Group {
    pub id: Uuid,
    pub name: String,
    pub member_count: u32,
    pub created_by: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct GroupList {
    pub groups: Vec<Group>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

/// `POST /v1/admin/groups`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateGroupRequest {
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct GroupMember {
    /// The member's identity-provider subject.
    pub subject: String,
    pub added_by: String,
    #[serde(with = "time::serde::rfc3339")]
    pub added_at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct GroupMemberList {
    pub members: Vec<GroupMember>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subjects_name_their_type() {
        let s = Subject {
            kind: SubjectType::Org,
            id: "acme".into(),
        };
        assert_eq!(
            serde_json::to_value(&s).unwrap(),
            serde_json::json!({"type": "org", "id": "acme"})
        );
        let r: CreatePermissionRequest = serde_json::from_value(serde_json::json!({
            "subject": {"type": "user", "id": "u1"}, "role": "commenter"
        }))
        .unwrap();
        assert_eq!(r.role, ShareRole::Commenter);
    }
}
