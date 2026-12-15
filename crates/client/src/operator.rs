//! The read-only operator API (`/v1/operator/*`, tui-console K12). Each call needs the
//! `rustdrive:admin` scope and `drive.operator.read` in the operator organization; a server
//! without `operator.enabled` answers 404.

use reqwest::Method;
use rustdrive_api_types::operator::{
    OperatorJobs, OperatorMoveDetail, OperatorMovePage, OperatorMovesQuery, OperatorOverview,
    OperatorShardList, OperatorSnapshotsQuery, OperatorTenantDetail, OperatorTenantPage,
    OperatorTenantsQuery, OperatorUsage, OperatorUsageQuery, OperatorUsageSnapshotPage,
};
use uuid::Uuid;

use crate::client::Client;
use crate::error::Result;

const V1: &str = "v1";
const OPERATOR: &str = "operator";

impl Client {
    /// `GET /v1/operator/overview` (`getOperatorOverview`).
    pub async fn operator_overview(&self) -> Result<OperatorOverview> {
        self.json(self.request(Method::GET, &[V1, OPERATOR, "overview"]))
            .await
    }

    /// `GET /v1/operator/shards` (`listOperatorShards`).
    pub async fn operator_shards(&self) -> Result<OperatorShardList> {
        self.json(self.request(Method::GET, &[V1, OPERATOR, "shards"]))
            .await
    }

    /// `GET /v1/operator/tenants` (`listOperatorTenants`): one page of placements.
    pub async fn operator_tenants(
        &self,
        query: &OperatorTenantsQuery,
    ) -> Result<OperatorTenantPage> {
        let builder = self
            .request(Method::GET, &[V1, OPERATOR, "tenants"])
            .query(query);
        self.json(builder).await
    }

    /// `GET /v1/operator/tenants/{orgId}` (`getOperatorTenant`).
    pub async fn operator_tenant(&self, org_id: &str) -> Result<OperatorTenantDetail> {
        self.json(self.request(Method::GET, &[V1, OPERATOR, "tenants", org_id]))
            .await
    }

    /// `GET /v1/operator/moves` (`listOperatorMoves`): one page of moves, newest first.
    pub async fn operator_moves(&self, query: &OperatorMovesQuery) -> Result<OperatorMovePage> {
        let builder = self
            .request(Method::GET, &[V1, OPERATOR, "moves"])
            .query(query);
        self.json(builder).await
    }

    /// `GET /v1/operator/moves/{moveId}` (`getOperatorMove`).
    pub async fn operator_move(&self, move_id: Uuid) -> Result<OperatorMoveDetail> {
        let id = move_id.to_string();
        self.json(self.request(Method::GET, &[V1, OPERATOR, "moves", id.as_str()]))
            .await
    }

    /// `GET /v1/operator/usage` (`getOperatorUsage`).
    pub async fn operator_usage(&self, query: &OperatorUsageQuery) -> Result<OperatorUsage> {
        let builder = self
            .request(Method::GET, &[V1, OPERATOR, "usage"])
            .query(query);
        self.json(builder).await
    }

    /// `GET /v1/operator/usage/snapshots` (`getOperatorUsageSnapshots`): the daily usage
    /// snapshots, with physical bytes, of one organization or of one page of tenants.
    pub async fn operator_usage_snapshots(
        &self,
        query: &OperatorSnapshotsQuery,
    ) -> Result<OperatorUsageSnapshotPage> {
        let builder = self
            .request(Method::GET, &[V1, OPERATOR, "usage", "snapshots"])
            .query(query);
        self.json(builder).await
    }

    /// `GET /v1/operator/jobs` (`getOperatorJobs`).
    pub async fn operator_jobs(&self) -> Result<OperatorJobs> {
        self.json(self.request(Method::GET, &[V1, OPERATOR, "jobs"]))
            .await
    }
}
