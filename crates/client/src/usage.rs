//! Storage usage (`/v1/usage`, `/v1/admin/usage...`; quotas Q15). `get_usage` needs
//! `rustdrive:read`; the rest need the `rustdrive:admin` scope and `drive.admin.quotas`, and a
//! cap change also `rustdrive:write`.

use reqwest::Method;
use rustdrive_api_types::usage::{
    AdminUsage, ListUserUsageQuery, PutCapRequest, SnapshotQuery, Usage, UsageSnapshotList,
    UserUsage, UserUsagePage,
};

use crate::client::Client;
use crate::error::Result;

const V1: &str = "v1";
const ADMIN: &str = "admin";
const USAGE: &str = "usage";

impl Client {
    /// `GET /v1/usage` (`getUsage`): the organization's figures and the caller's own.
    pub async fn get_usage(&self) -> Result<Usage> {
        self.json(self.request(Method::GET, &[V1, USAGE])).await
    }

    /// `GET /v1/admin/usage` (`getAdminUsage`): the usage view with the plan's state.
    pub async fn get_admin_usage(&self) -> Result<AdminUsage> {
        self.json(self.request(Method::GET, &[V1, ADMIN, USAGE]))
            .await
    }

    /// `GET /v1/admin/usage/users` (`listUserUsage`): one page of users with their caps.
    pub async fn list_user_usage(&self, query: &ListUserUsageQuery) -> Result<UserUsagePage> {
        let builder = self
            .request(Method::GET, &[V1, ADMIN, USAGE, "users"])
            .query(query);
        self.json(builder).await
    }

    /// `PUT /v1/admin/usage/users/{subject}/cap` (`putUserCap`): set a user's cap.
    pub async fn put_user_cap(&self, subject: &str, request: &PutCapRequest) -> Result<UserUsage> {
        let builder = self
            .request(Method::PUT, &[V1, ADMIN, USAGE, "users", subject, "cap"])
            .json(request);
        self.json(builder).await
    }

    /// `DELETE /v1/admin/usage/users/{subject}/cap` (`deleteUserCap`): remove a user's cap.
    pub async fn delete_user_cap(&self, subject: &str) -> Result<()> {
        let builder = self.request(Method::DELETE, &[V1, ADMIN, USAGE, "users", subject, "cap"]);
        self.empty(builder).await.map(drop)
    }

    /// `POST /v1/admin/usage/refresh-plan` (`refreshPlan`): queue a plan sync (202).
    pub async fn refresh_plan(&self) -> Result<()> {
        let builder = self.request(Method::POST, &[V1, ADMIN, USAGE, "refresh-plan"]);
        self.empty(builder).await.map(drop)
    }

    /// `GET /v1/admin/usage/snapshots` (`listUsageSnapshots`): daily snapshots, oldest first.
    pub async fn list_usage_snapshots(&self, query: &SnapshotQuery) -> Result<UsageSnapshotList> {
        let builder = self
            .request(Method::GET, &[V1, ADMIN, USAGE, "snapshots"])
            .query(query);
        self.json(builder).await
    }
}
