//! The operator area of [`crate::remote::Remote`] (decisions K6 and K12): the read-only
//! `/v1/operator/*` calls of the Operator section's screens (`screens/operator/`). Everything of
//! the area lives in this directory:
//!
//! - this trait, one method per call, each with a default body returning the module's
//!   `unsupported("<method>")`, so test doubles that cover other areas keep compiling;
//! - `types.rs`: the view models the screens see (never `rustdrive-api-types`);
//! - `fake.rs`: the in-memory answers, stored in [`fake::FakeOperator`], with each call recorded
//!   as a [`fake::OperatorCall`] and the demo install in [`fake::demo`];
//! - `http.rs`: the REST implementation over `rustdrive_client::Client`.

pub mod fake;
mod http;
pub mod types;

use async_trait::async_trait;

use self::types::Overview;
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
}
