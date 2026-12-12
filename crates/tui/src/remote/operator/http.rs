//! The operator area over the REST API: each method takes the session's client from
//! `HttpRemote::client` and maps the operator DTOs to the view models of `types.rs`
//! (`convert.rs`). Errors keep the server's meaning (K18): 404 is [`RemoteError::NotFound`]
//! (the operator API is off, or no such tenant or move), 403 `Forbidden`, 429 and 503 carry
//! `Retry-After`, so an undetermined answer is never shown as allowed or empty. Tested against
//! the real `/v1` router with the operator API on and off (`tests.rs`).
//!
//! [`RemoteError::NotFound`]: crate::remote::RemoteError::NotFound

mod convert;
#[cfg(test)]
mod tests;

use async_trait::async_trait;
use rustdrive_client::types::operator::{
    OperatorMovesQuery, OperatorTenantsQuery, OperatorUsageQuery,
};
use uuid::Uuid;

use super::OperatorRemote;
use super::types::{
    JobBacklog, MoveDetail, MovePage, MoveQuery, Overview, ShardList, TenantDetail, TenantPage,
    TenantQuery, UsageReport,
};
use crate::remote::RemoteResult;
use crate::remote::http::HttpRemote;

#[async_trait]
impl OperatorRemote for HttpRemote {
    async fn overview(&self) -> RemoteResult<Overview> {
        let overview = self.client().await?.operator_overview().await?;
        Ok(convert::overview(overview))
    }

    async fn shards(&self) -> RemoteResult<ShardList> {
        let list = self.client().await?.operator_shards().await?;
        Ok(convert::shard_list(list))
    }

    async fn tenants(&self, query: &TenantQuery) -> RemoteResult<TenantPage> {
        let query = OperatorTenantsQuery {
            shard: query.shard.clone(),
            state: query.state.clone(),
            page_size: Some(query.page_size),
            page_token: query.page_token.clone(),
        };
        let page = self.client().await?.operator_tenants(&query).await?;
        Ok(convert::tenant_page(page))
    }

    async fn tenant(&self, org_id: &str) -> RemoteResult<TenantDetail> {
        // The client puts `org_id` in one path segment, percent-encoded.
        let detail = self.client().await?.operator_tenant(org_id).await?;
        Ok(convert::tenant_detail(detail))
    }

    async fn moves(&self, query: &MoveQuery) -> RemoteResult<MovePage> {
        // Sent always: the server's default is `unfinished`, the screen's is `all`.
        let query = OperatorMovesQuery {
            state: Some(query.filter.as_str().to_owned()),
            page_size: Some(query.page_size),
            page_token: query.page_token.clone(),
        };
        let page = self.client().await?.operator_moves(&query).await?;
        Ok(convert::move_page(page))
    }

    async fn move_detail(&self, id: Uuid) -> RemoteResult<MoveDetail> {
        let detail = self.client().await?.operator_move(id).await?;
        Ok(convert::move_detail(detail))
    }

    async fn install_usage(&self, top: u16) -> RemoteResult<UsageReport> {
        let query = OperatorUsageQuery { top: Some(top) };
        let usage = self.client().await?.operator_usage(&query).await?;
        Ok(convert::usage(usage))
    }

    async fn job_backlog(&self) -> RemoteResult<JobBacklog> {
        let jobs = self.client().await?.operator_jobs().await?;
        Ok(convert::jobs(jobs))
    }
}
