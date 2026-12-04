//! Groups of users (`/v1/admin/groups`). Each operation needs the `rustdrive:admin` scope and
//! the `drive.admin.groups` permission.

use reqwest::Method;
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::sharing::{
    CreateGroupRequest, Group, GroupList, GroupMember, GroupMemberList,
};
use uuid::Uuid;

use crate::client::Client;
use crate::error::Result;

fn group_path(group_id: Uuid, rest: &[&str]) -> Vec<String> {
    let mut segments = vec![
        "v1".to_owned(),
        "admin".to_owned(),
        "groups".to_owned(),
        group_id.to_string(),
    ];
    segments.extend(rest.iter().map(|s| (*s).to_owned()));
    segments
}

impl Client {
    /// `GET /v1/admin/groups` (`listGroups`).
    pub async fn list_groups(&self, query: &PageQuery) -> Result<GroupList> {
        let builder = self
            .request(Method::GET, &["v1", "admin", "groups"])
            .query(query);
        self.json(builder).await
    }

    /// `POST /v1/admin/groups` (`createGroup`): names are unique within the tenant (409).
    pub async fn create_group(&self, request: &CreateGroupRequest) -> Result<Group> {
        let builder = self
            .request(Method::POST, &["v1", "admin", "groups"])
            .json(request);
        self.json(builder).await
    }

    /// `DELETE /v1/admin/groups/{groupId}` (`deleteGroup`): every grant made to the group ends.
    pub async fn delete_group(&self, group_id: Uuid) -> Result<()> {
        let builder = self.request(Method::DELETE, &group_path(group_id, &[]));
        self.empty(builder).await.map(drop)
    }

    /// `GET /v1/admin/groups/{groupId}/members` (`listGroupMembers`).
    pub async fn list_group_members(
        &self,
        group_id: Uuid,
        query: &PageQuery,
    ) -> Result<GroupMemberList> {
        let builder = self
            .request(Method::GET, &group_path(group_id, &["members"]))
            .query(query);
        self.json(builder).await
    }

    /// `PUT /v1/admin/groups/{groupId}/members/{subject}` (`putGroupMember`): add a user
    /// (idempotent).
    pub async fn put_group_member(&self, group_id: Uuid, subject: &str) -> Result<GroupMember> {
        let builder = self.request(Method::PUT, &group_path(group_id, &["members", subject]));
        self.json(builder).await
    }

    /// `DELETE /v1/admin/groups/{groupId}/members/{subject}` (`removeGroupMember`).
    pub async fn remove_group_member(&self, group_id: Uuid, subject: &str) -> Result<()> {
        let builder = self.request(Method::DELETE, &group_path(group_id, &["members", subject]));
        self.empty(builder).await.map(drop)
    }
}
