//! The read-only operator use cases (tui-console K11–K14): shards, placements, moves and
//! cross-shard reports of the whole installation, for `/v1/operator/*` and for the operator
//! commands (`rustdrive admin shard list`, `tenant list|show`).
//!
//! - **Who.** An [`OperatorContext`] is the only way in. From a request it is built by
//!   [`OperatorContext::authorize`]: the `rustdrive:admin` scope and `drive.operator.read` in the
//!   operator organization. The operator commands build one with
//!   [`OperatorContext::trusted_host`]: they run on a host that holds the database credentials.
//! - **What.** [`OperatorServices`] holds the catalog and the served shards' report readers,
//!   never a tenant's services, so no operator use case can reach tenant content.
//! - **No tenant content (K14).** Every answer type in [`types`] carries identifiers, counts,
//!   sizes, states, steps, timestamps and bounded reasons only; the raw verification and
//!   replication records of a move are reduced here.
//! - **Undetermined is 503.** A catalog that does not answer fails the request with 503 and
//!   `Retry-After`; a shard that does not answer within [`API_SHARD_TIMEOUT`] is named in
//!   `shards_failed` beside the others' rows, never reported as zero.

mod cache;
mod moves;
mod overview;
mod reports;
mod shards;
mod snapshots;
mod tenants;
pub mod types;

#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use rustdrive_domain::shard::{Shard, ShardId, ShardState};
use rustdrive_domain::{InstallPermission, Rate, Scope, TenantId, Timestamp};

pub use cache::AnswerCache;
pub use moves::{move_detail, moves};
pub use overview::overview;
pub use reports::{MAX_TOP, jobs, usage};
pub use shards::shards;
pub use snapshots::{
    DEFAULT_SNAPSHOT_DAYS, MAX_SNAPSHOT_DAYS, SnapshotQuery, snapshot_range, usage_snapshots,
};
pub use tenants::{placement, placements, tenant, tenants};

use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::ports::clock::Clock;
use crate::ports::health::HealthProbe;
use crate::ports::operator_catalog::OperatorCatalog;
use crate::ports::rate_limiter::{RateKey, RateLimiter};
use crate::ports::shard_reports::ShardReports;
use crate::ports::tenant_directory::TenantDirectory;
use crate::tenancy::reports::{PartialReport, ShardFailure, fan_out};
use types::ShardFailed;

/// How long an operator request waits for one shard (the operator commands wait
/// [`crate::tenancy::reports::SHARD_TIMEOUT`]).
pub const API_SHARD_TIMEOUT: Duration = Duration::from_secs(5);
/// The longest reason or error an answer carries, in characters.
pub const MAX_REASON_CHARS: usize = 300;
/// The moves a tenant's detail lists.
pub const TENANT_MOVES: u16 = 20;
/// How long a client waits after a catalog that did not answer.
const RETRY_AFTER: Duration = Duration::from_secs(5);

/// Who reads operator data. Never built from a tenant's grants alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperatorContext {
    subject: String,
    request_id: Option<String>,
}

impl OperatorContext {
    /// The operator behind `ctx`: 403 `insufficient_scope` without `rustdrive:admin`, 403
    /// `forbidden` without `drive.operator.read` in the operator organization (K11.4, K11.8).
    /// The caller records a denial first (`crate::auth::permissions`).
    pub fn authorize(ctx: &RequestContext) -> Result<Self, AppError> {
        ctx.require_scope(Scope::Admin)?;
        let needed = InstallPermission::OperatorRead;
        if !ctx.has_install_permission(needed) {
            return Err(AppError::forbidden(format!(
                "this operation needs the `{}` permission",
                needed.as_str()
            )));
        }
        Ok(Self {
            subject: ctx.subject.as_str().to_owned(),
            request_id: ctx.request_id.clone(),
        })
    }

    /// An operator command on a host holding the database credentials (`cli:<user>`). Only
    /// the binary's `rustdrive admin` commands call this; no interface crate does.
    pub fn trusted_host(operator: impl Into<String>) -> Self {
        Self {
            subject: operator.into(),
            request_id: None,
        }
    }

    pub fn subject(&self) -> &str {
        &self.subject
    }

    pub fn request_id(&self) -> Option<&str> {
        self.request_id.as_deref()
    }
}

/// One shard this node serves.
#[derive(Debug, Clone)]
pub struct OperatorShard {
    pub id: ShardId,
    pub reports: Arc<dyn ShardReports>,
    /// The node's readiness probe of the shard (`shard:<id>`); `None` on the operator
    /// commands, which report no readiness.
    pub probe: Option<Arc<dyn HealthProbe>>,
}

/// What this node is, for the overview: node-local figures (K13).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeInfo {
    pub version: String,
    pub roles: Vec<String>,
    pub started_at: Timestamp,
}

/// The per-subject request limit (`operator.rate_per_minute`).
#[derive(Debug, Clone)]
pub struct OperatorLimit {
    pub limiter: Arc<dyn RateLimiter>,
    pub rate: Rate,
}

/// The ports the operator use cases read, and nothing of any tenant's.
#[derive(Debug, Clone)]
pub struct OperatorServices {
    pub catalog: Arc<dyn OperatorCatalog>,
    pub directory: Arc<dyn TenantDirectory>,
    /// The shards this node serves, by ID.
    pub shards: Vec<OperatorShard>,
    pub shard_timeout: Duration,
    pub probe_timeout: Duration,
    pub node: NodeInfo,
    pub clock: Arc<dyn Clock>,
    pub cache: AnswerCache,
    /// `None` on the operator commands.
    pub limit: Option<OperatorLimit>,
}

impl OperatorServices {
    /// Takes one permit of `op`'s request limit: 429 `rate_limited` with `Retry-After` when
    /// spent, and 503 with `Retry-After` when the limiter does not answer (K11.6). Checked
    /// before any operator query runs.
    pub async fn admit(&self, op: &OperatorContext) -> Result<(), AppError> {
        let Some(limit) = &self.limit else {
            return Ok(());
        };
        let key = RateKey::new("operator.read", op.subject());
        limit
            .limiter
            .require(&key, limit.rate)
            .await
            .map_err(undetermined)
    }

    fn reports_of(&self, shard: &ShardId) -> Option<Arc<dyn ShardReports>> {
        self.shards
            .iter()
            .find(|s| &s.id == shard)
            .map(|s| s.reports.clone())
    }

    /// Asks every served shard `query` at once, each for at most `shard_timeout`.
    async fn ask_all<T, F, Fut>(&self, query: F) -> PartialReport<T>
    where
        F: Fn(Arc<dyn ShardReports>) -> Fut,
        Fut: Future<Output = Result<Vec<T>, AppError>>,
    {
        let queries = self
            .shards
            .iter()
            .map(|s| (s.id.clone(), query(s.reports.clone())));
        PartialReport::collect(fan_out(queries, self.shard_timeout)).await
    }

    /// Asks the served shards of `by_shard` `query` with that shard's tenants. Shards this
    /// node does not serve fail as [`not_served`].
    async fn ask_each<T, F, Fut>(
        &self,
        by_shard: Vec<(ShardId, Vec<TenantId>)>,
        query: F,
    ) -> PartialReport<T>
    where
        F: Fn(Arc<dyn ShardReports>, Vec<TenantId>) -> Fut,
        Fut: Future<Output = Result<Vec<T>, AppError>>,
    {
        let mut missing = Vec::new();
        let mut queries = Vec::new();
        for (shard, tenants) in by_shard {
            match self.reports_of(&shard) {
                Some(reports) => queries.push((shard, query(reports, tenants))),
                None => missing.push(not_served(shard)),
            }
        }
        let mut report = PartialReport::collect(fan_out(queries, self.shard_timeout)).await;
        report.failed.extend(missing);
        report.failed.sort_by(|a, b| a.shard.cmp(&b.shard));
        report
    }

    /// The registered shards that may hold tenants (not retired) and that this node does not
    /// serve: a fan-out cannot ask them, so they are failed, never zero.
    fn unserved(&self, registered: &[Shard]) -> Vec<ShardFailure> {
        registered
            .iter()
            .filter(|s| s.state != ShardState::Retired && self.reports_of(&s.id).is_none())
            .map(|s| not_served(s.id.clone()))
            .collect()
    }
}

fn not_served(shard: ShardId) -> ShardFailure {
    ShardFailure {
        shard,
        reason: "not served by the answering node".into(),
    }
}

/// `reason` cut to [`MAX_REASON_CHARS`] characters.
pub fn bounded(reason: &str) -> String {
    reason.chars().take(MAX_REASON_CHARS).collect()
}

/// The failures of several fan-outs, one per shard (the first reason), by shard ID, bounded.
fn shards_failed<'a>(failures: impl IntoIterator<Item = &'a ShardFailure>) -> Vec<ShardFailed> {
    let mut out: Vec<ShardFailed> = Vec::new();
    for failure in failures {
        if out.iter().all(|f| f.shard != failure.shard) {
            out.push(ShardFailed {
                shard: failure.shard.clone(),
                reason: bounded(&failure.reason),
            });
        }
    }
    out.sort_by(|a, b| a.shard.cmp(&b.shard));
    out
}

/// An error as an operator request's answer: a dependency that did not answer (the catalog,
/// the request limiter, the audit append of a denial) is 503 with `Retry-After`
/// (undetermined, K11.6); anything else is unchanged.
pub fn undetermined(err: AppError) -> AppError {
    let unanswered = matches!(
        err.code(),
        ErrorCode::Unavailable | ErrorCode::ShardUnavailable
    );
    if unanswered && err.retry_after().is_none() {
        err.with_retry_after(RETRY_AFTER)
    } else {
        err
    }
}
