//! The operator area of [`crate::remote::Remote`] (decisions K6 and K12): the read-only
//! `/v1/operator/*` calls of the Operator section's screens (`screens/operator/`). Everything of
//! the area lives in this directory:
//!
//! - this trait, one method per call, each with a default body returning the module's
//!   `unsupported("<method>")`, so test doubles that cover other areas keep compiling;
//! - `types.rs`: the view models the screens see (never `rustdrive-api-types`);
//! - `fake.rs`: the in-memory answers, stored in [`fake::FakeOperator`], with each call recorded
//!   as a [`fake::OperatorCall`]; `demo.rs`: the demo install of `rustdrive tui --demo`;
//! - `http.rs`: the REST implementation over `rustdrive_client::Client`.
//!
//! Method names carry the area where another area could use the same word (`job_backlog`,
//! `install_usage`), because screens call them on `&dyn Remote`, where two traits' methods of
//! one name would be ambiguous.

pub mod demo;
pub mod fake;
mod http;
pub mod types;

use async_trait::async_trait;
use uuid::Uuid;

use self::types::{
    JobBacklog, MoveDetail, MovePage, MoveQuery, Overview, ShardList, TenantDetail, TenantPage,
    TenantQuery, UsageReport,
};
use super::{RemoteResult, unsupported};

/// The operator calls. The server answers them only to holders of `drive.operator.read` in the
/// operator organization with the `rustdrive:admin` scope; with the operator API off it answers
/// 404 ([`crate::remote::RemoteError::NotFound`]).
#[async_trait]
pub trait OperatorRemote: Send + Sync {
    /// `GET /v1/operator/overview`: shards, tenants, moves, jobs and usage across the install
    /// (Home's Install tile, the Operator → Overview screen).
    async fn overview(&self) -> RemoteResult<Overview> {
        unsupported("overview")
    }

    /// `GET /v1/operator/shards`: every registered shard and this node's readiness probe.
    async fn shards(&self) -> RemoteResult<ShardList> {
        unsupported("shards")
    }

    /// `GET /v1/operator/tenants`: one page of tenant placements with their sizes.
    async fn tenants(&self, _query: &TenantQuery) -> RemoteResult<TenantPage> {
        unsupported("tenants")
    }

    /// `GET /v1/operator/tenants/{orgId}`: one tenant's placement, audit state and moves.
    async fn tenant(&self, _org_id: &str) -> RemoteResult<TenantDetail> {
        unsupported("tenant")
    }

    /// `GET /v1/operator/moves`: one page of tenant moves, newest first.
    async fn moves(&self, _query: &MoveQuery) -> RemoteResult<MovePage> {
        unsupported("moves")
    }

    /// `GET /v1/operator/moves/{moveId}`: one move with its verification summary.
    async fn move_detail(&self, _id: Uuid) -> RemoteResult<MoveDetail> {
        unsupported("move_detail")
    }

    /// `GET /v1/operator/usage?top=`: storage per shard and the `top` largest tenants.
    async fn install_usage(&self, _top: u16) -> RemoteResult<UsageReport> {
        unsupported("install_usage")
    }

    /// `GET /v1/operator/jobs`: the job backlog per shard and kind.
    async fn job_backlog(&self) -> RemoteResult<JobBacklog> {
        unsupported("job_backlog")
    }
}
