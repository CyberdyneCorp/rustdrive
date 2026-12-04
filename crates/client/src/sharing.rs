//! Grants on files and folders, ownership transfer and shared-with-me
//! (`/v1/files/{fileId}/permissions`, `/v1/files/{fileId}/transfer-ownership`,
//! `/v1/shared-with-me`).
//!
//! Errors to expect besides the common ones: 409 `last_owner` when a change would leave a node
//! without an owner, 422 `invalid_role_for_subject` and `invalid_subject`, and 503 `unavailable`
//! when the authorization service did not confirm the change (nothing was granted).

use reqwest::Method;
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::sharing::{
    CreatePermissionRequest, Permission, PermissionList, SharedWithMeList,
    TransferOwnershipRequest, UpdatePermissionRequest,
};
use uuid::Uuid;

use crate::client::Client;
use crate::error::Result;
use crate::files::file_path;

fn permission_path(file_id: Uuid, permission_id: Uuid) -> Vec<String> {
    let permission = permission_id.to_string();
    file_path(file_id, &["permissions", permission.as_str()])
}

impl Client {
    /// `GET /v1/files/{fileId}/permissions` (`listPermissions`): direct grants first, then
    /// inherited ones with the folder they come from.
    pub async fn list_permissions(
        &self,
        file_id: Uuid,
        query: &PageQuery,
    ) -> Result<PermissionList> {
        let builder = self
            .request(Method::GET, &file_path(file_id, &["permissions"]))
            .query(query);
        self.json(builder).await
    }

    /// `POST /v1/files/{fileId}/permissions` (`createPermission`): grant a role (needs
    /// `manage`).
    pub async fn create_permission(
        &self,
        file_id: Uuid,
        request: &CreatePermissionRequest,
    ) -> Result<Permission> {
        let builder = self
            .request(Method::POST, &file_path(file_id, &["permissions"]))
            .json(request);
        self.json(builder).await
    }

    /// `PATCH /v1/files/{fileId}/permissions/{permissionId}` (`updatePermission`): change a
    /// direct grant's role.
    pub async fn update_permission(
        &self,
        file_id: Uuid,
        permission_id: Uuid,
        request: &UpdatePermissionRequest,
    ) -> Result<Permission> {
        let builder = self
            .request(Method::PATCH, &permission_path(file_id, permission_id))
            .json(request);
        self.json(builder).await
    }

    /// `DELETE /v1/files/{fileId}/permissions/{permissionId}` (`deletePermission`): revoke a
    /// direct grant.
    pub async fn delete_permission(&self, file_id: Uuid, permission_id: Uuid) -> Result<()> {
        let builder = self.request(Method::DELETE, &permission_path(file_id, permission_id));
        self.empty(builder).await.map(drop)
    }

    /// `POST /v1/files/{fileId}/transfer-ownership` (`transferOwnership`): make another user
    /// the owner; answers the new owner's grant.
    pub async fn transfer_ownership(
        &self,
        file_id: Uuid,
        request: &TransferOwnershipRequest,
    ) -> Result<Permission> {
        let builder = self
            .request(Method::POST, &file_path(file_id, &["transfer-ownership"]))
            .json(request);
        self.json(builder).await
    }

    /// `GET /v1/shared-with-me` (`listSharedWithMe`): newest share first. `truncated` tells
    /// that group and organization shares were cut at 10,000 candidates.
    pub async fn list_shared_with_me(&self, query: &PageQuery) -> Result<SharedWithMeList> {
        let builder = self
            .request(Method::GET, &["v1", "shared-with-me"])
            .query(query);
        self.json(builder).await
    }
}
