//! The operator area over the REST API.
//!
//! This branch builds on `console/base`, which has no operator client yet
//! (`rustdrive_client::Client::operator_*`, task A.8). Until it lands, every call answers
//! [`RemoteError::Unavailable`]: the screens keep what they have, mark it stale and back off, and
//! nothing is shown as allowed or empty because the answer is undetermined (K11.6). The Operator
//! section is reachable only with `drive.operator.read` in `installPermissions`, which a server
//! without the operator API never lists.
//!
//! Once the client is there, each method takes the session's client from `HttpRemote::client`
//! and maps the operator DTOs to the view models of `types.rs`, tested against the real `/v1`
//! router with the operator API enabled (`crate::remote::http::test_server`).

use async_trait::async_trait;
use uuid::Uuid;

use super::OperatorRemote;
use super::types::{
    JobBacklog, MoveDetail, MovePage, MoveQuery, Overview, ShardList, TenantDetail, TenantPage,
    TenantQuery, UsageReport,
};
use crate::remote::http::HttpRemote;
use crate::remote::{RemoteError, RemoteResult};

/// The answer of every call until the operator client is wired.
fn pending<T>() -> RemoteResult<T> {
    Err(RemoteError::Unavailable { retry_after: None })
}

#[async_trait]
impl OperatorRemote for HttpRemote {
    async fn overview(&self) -> RemoteResult<Overview> {
        pending()
    }

    async fn shards(&self) -> RemoteResult<ShardList> {
        pending()
    }

    async fn tenants(&self, _query: &TenantQuery) -> RemoteResult<TenantPage> {
        pending()
    }

    async fn tenant(&self, _org_id: &str) -> RemoteResult<TenantDetail> {
        pending()
    }

    async fn moves(&self, _query: &MoveQuery) -> RemoteResult<MovePage> {
        pending()
    }

    async fn move_detail(&self, _id: Uuid) -> RemoteResult<MoveDetail> {
        pending()
    }

    async fn install_usage(&self, _top: u16) -> RemoteResult<UsageReport> {
        pending()
    }

    async fn job_backlog(&self) -> RemoteResult<JobBacklog> {
        pending()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn every_call_is_undetermined_until_the_client_is_wired() {
        let (remote, _dir) = crate::remote::http::test_server::serve_as("token").await;
        let unavailable = RemoteError::Unavailable { retry_after: None };
        assert_eq!(remote.overview().await, Err(unavailable.clone()));
        assert_eq!(remote.job_backlog().await, Err(unavailable));
    }
}
