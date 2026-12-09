//! `rustdrive_authz_check_duration_seconds{backend}` (phase 7, S12): decorators that time the
//! checks reaching the authorization backend.
//!
//! - [`TimedRebac`] wraps the Pyloros `RebacPort` *under* the decision cache, so only misses
//!   are timed (`backend="pyloros"`).
//! - [`TimedAuthz`] wraps the interim Postgres `AuthzPort` (`backend="postgres"`), which has no
//!   cache: every check reaches it.
//!
//! Lookups and writes pass through untimed. Errors are timed too: a slow failure is still time
//! a request waited.

use std::sync::Arc;

use async_trait::async_trait;
use rustdrive_domain::{
    Access, BulkCheck, Check, DriveId, Lookup, Node, NodeId, RelationshipBatch, SubjectId,
};
use tokio::time::Instant;

use crate::context::RequestContext;
use crate::error::AppError;
use crate::metrics::{AuthzBackend, record_authz_check};
use crate::ports::{AuthzPort, Decision, LookupPage, RebacError, RebacPort, ResourcePage};

/// Times `f` as one check of `backend`.
async fn timed<T>(backend: AuthzBackend, f: impl Future<Output = T>) -> T {
    let started = Instant::now();
    let out = f.await;
    record_authz_check(backend, started.elapsed());
    out
}

/// A `RebacPort` whose checks are timed as `pyloros`.
#[derive(Debug, Clone)]
pub struct TimedRebac(pub Arc<dyn RebacPort>);

#[async_trait]
impl RebacPort for TimedRebac {
    async fn check(&self, check: &Check) -> Result<Decision, RebacError> {
        timed(AuthzBackend::Pyloros, self.0.check(check)).await
    }

    async fn check_bulk(&self, checks: &BulkCheck) -> Result<Vec<Decision>, RebacError> {
        timed(AuthzBackend::Pyloros, self.0.check_bulk(checks)).await
    }

    async fn lookup_resources(
        &self,
        lookup: &Lookup,
        page: &LookupPage,
    ) -> Result<ResourcePage, RebacError> {
        self.0.lookup_resources(lookup, page).await
    }

    async fn write(&self, batch: &RelationshipBatch) -> Result<(), RebacError> {
        self.0.write(batch).await
    }
}

/// An `AuthzPort` whose decisions are timed as `postgres`.
#[derive(Debug, Clone)]
pub struct TimedAuthz(pub Arc<dyn AuthzPort>);

const POSTGRES: AuthzBackend = AuthzBackend::Postgres;

#[async_trait]
impl AuthzPort for TimedAuthz {
    async fn node_access(
        &self,
        ctx: &RequestContext,
        node: NodeId,
    ) -> Result<Option<Access>, AppError> {
        timed(POSTGRES, self.0.node_access(ctx, node)).await
    }

    async fn nodes_access(
        &self,
        ctx: &RequestContext,
        nodes: &[NodeId],
    ) -> Result<Vec<Option<Access>>, AppError> {
        timed(POSTGRES, self.0.nodes_access(ctx, nodes)).await
    }

    async fn readable_nodes(
        &self,
        ctx: &RequestContext,
        nodes: &[Node],
    ) -> Result<Vec<bool>, AppError> {
        timed(POSTGRES, self.0.readable_nodes(ctx, nodes)).await
    }

    async fn readers_among(
        &self,
        ctx: &RequestContext,
        node: NodeId,
        users: &[SubjectId],
    ) -> Result<Vec<bool>, AppError> {
        timed(POSTGRES, self.0.readers_among(ctx, node, users)).await
    }

    async fn drive_access(
        &self,
        ctx: &RequestContext,
        drive: DriveId,
    ) -> Result<Option<Access>, AppError> {
        timed(POSTGRES, self.0.drive_access(ctx, drive)).await
    }

    async fn readable_drives(
        &self,
        ctx: &RequestContext,
    ) -> Result<Vec<(DriveId, Access)>, AppError> {
        timed(POSTGRES, self.0.readable_drives(ctx)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authz::CachedRebac;
    use crate::fakes::{FakeRebac, FakeWorld};
    use crate::metrics::AUTHZ_CHECK_DURATION;
    use crate::metrics::testing::recorded;
    use rustdrive_domain::{ObjectRef, TenantId};
    use std::time::Duration;
    use uuid::Uuid;

    #[tokio::test]
    async fn only_checks_that_miss_the_cache_are_timed() {
        let tenant = TenantId::from_uuid(Uuid::from_u128(0xA));
        let file = ObjectRef::file(tenant, NodeId::from_uuid(Uuid::from_u128(1)));
        let check = Check::new(tenant, SubjectId::new("u"), Access::Read, file).unwrap();
        let timed = Arc::new(TimedRebac(Arc::new(FakeRebac::default())));
        let cache = CachedRebac::new(timed, Duration::from_secs(5));
        let ((), got) = recorded(async {
            cache.check(&check).await.unwrap();
            cache.check(&check).await.unwrap();
        })
        .await;
        let count = format!("{AUTHZ_CHECK_DURATION}_count");
        assert_eq!(got.value(&count, &[("backend", "pyloros")]), Some(1.0));
    }

    #[tokio::test]
    async fn every_postgres_decision_is_timed() {
        let world = FakeWorld::new();
        let authz = TimedAuthz(world.authz.clone());
        let ctx = world.ctx("alice");
        let ((), got) = recorded(async {
            authz.readable_drives(&ctx).await.unwrap();
            let node = NodeId::from_uuid(Uuid::from_u128(7));
            authz.node_access(&ctx, node).await.unwrap();
        })
        .await;
        let count = format!("{AUTHZ_CHECK_DURATION}_count");
        assert_eq!(got.value(&count, &[("backend", "postgres")]), Some(2.0));
    }
}
