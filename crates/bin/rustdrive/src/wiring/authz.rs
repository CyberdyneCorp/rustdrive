//! Authorization (`authz.backend`, decision B1).
//!
//! - `postgres`: the interim drive-membership rule (design D5) over Postgres; see
//!   `docs/authz.md`. Removed at the phase-2 exit gate.
//! - `pyloros`: [`RebacAuthz`] over the Pyloros `ReBAC` graph. The membership tables only name
//!   the candidate drives of a drive listing; the graph decides.

use std::sync::Arc;

use async_trait::async_trait;
use rustdrive_application::UnitOfWork;
use rustdrive_application::authz::RebacAuthz;
use rustdrive_application::ports::{
    AuthzPort, Decision, LookupPage, RebacError, RebacPort, ResourcePage,
};
use rustdrive_domain::{BulkCheck, Check, Lookup, RelationshipBatch};
use rustdrive_postgres::{Database, PgAuthz};

use crate::config::{AuthzBackend, Config};

/// Whether this build has the Pyloros `ReBAC` adapter behind [`rebac`]. Until it does,
/// `authz.backend = "pyloros"` stops startup (`Config::validate_for`) instead of answering 503
/// to every request.
pub const PYLOROS_REBAC_WIRED: bool = false;

pub fn authz(config: &Config, db: &Database, uow: Arc<dyn UnitOfWork>) -> Arc<dyn AuthzPort> {
    select(config.authz.backend, Arc::new(PgAuthz::new(db)), uow, rebac)
}

/// The `AuthzPort` of `backend`; `rebac` is built only for `pyloros`.
fn select(
    backend: AuthzBackend,
    memberships: Arc<dyn AuthzPort>,
    uow: Arc<dyn UnitOfWork>,
    rebac: impl FnOnce() -> Arc<dyn RebacPort>,
) -> Arc<dyn AuthzPort> {
    match backend {
        AuthzBackend::Postgres => memberships,
        AuthzBackend::Pyloros => Arc::new(RebacAuthz::new(rebac(), uow, memberships)),
    }
}

/// The `ReBAC` graph. The Pyloros adapter replaces this placeholder (and sets
/// [`PYLOROS_REBAC_WIRED`]).
fn rebac() -> Arc<dyn RebacPort> {
    Arc::new(UnwiredRebac)
}

/// Fails closed: every call is 503 `unavailable`.
#[derive(Debug)]
struct UnwiredRebac;

impl UnwiredRebac {
    fn unavailable<T>() -> Result<T, RebacError> {
        Err(RebacError::Unavailable(
            "the Pyloros ReBAC adapter is not available in this build".into(),
        ))
    }
}

#[async_trait]
impl RebacPort for UnwiredRebac {
    async fn check(&self, _: &Check) -> Result<Decision, RebacError> {
        Self::unavailable()
    }

    async fn check_bulk(&self, _: &BulkCheck) -> Result<Vec<Decision>, RebacError> {
        Self::unavailable()
    }

    async fn lookup_resources(
        &self,
        _: &Lookup,
        _: &LookupPage,
    ) -> Result<ResourcePage, RebacError> {
        Self::unavailable()
    }

    async fn write(&self, _: &RelationshipBatch) -> Result<(), RebacError> {
        Self::unavailable()
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_application::ErrorCode;
    use rustdrive_application::fakes::{FakeRebac, FakeWorld, TestAuthz};
    use rustdrive_domain::Access;

    use super::*;

    /// `authz.backend` takes effect: `postgres` answers from the membership rows without
    /// building a graph client, `pyloros` asks the graph.
    #[tokio::test]
    async fn the_backend_setting_picks_who_decides() {
        let world = FakeWorld::with_authz(TestAuthz::Phase1);
        let (drive, _) = world.personal_drive("alice").await;
        let alice = world.ctx("alice");

        let postgres = select(
            AuthzBackend::Postgres,
            world.authz.clone(),
            world.uow.clone(),
            || panic!("the postgres backend builds no graph client"),
        );
        let level = postgres.drive_access(&alice, drive.id).await.unwrap();
        assert_eq!(level, Some(Access::Manage));

        let graph = Arc::new(FakeRebac::default());
        let pyloros = select(
            AuthzBackend::Pyloros,
            world.authz.clone(),
            world.uow.clone(),
            || graph.clone(),
        );
        let level = pyloros.drive_access(&alice, drive.id).await.unwrap();
        assert_eq!(level, None, "the empty graph has the final say");
        assert_eq!(graph.calls(), 1);
    }

    #[tokio::test]
    async fn without_the_adapter_the_graph_fails_closed() {
        let world = FakeWorld::with_authz(TestAuthz::Phase1);
        let (drive, _) = world.personal_drive("alice").await;
        let pyloros = select(
            AuthzBackend::Pyloros,
            world.authz.clone(),
            world.uow.clone(),
            rebac,
        );
        let err = pyloros
            .drive_access(&world.ctx("alice"), drive.id)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Unavailable);
    }
}
