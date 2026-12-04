//! Authorization: the interim drive-membership rule (design D5). Placeholder until the
//! Postgres `AuthzPort` lands (W2-TENANCY).

use std::sync::Arc;

use async_trait::async_trait;
use rustdrive_application::ports::AuthzPort;
use rustdrive_application::{AppError, RequestContext};
use rustdrive_domain::{Access, DriveId, NodeId};
use rustdrive_postgres::Database;

use super::not_wired;

pub fn authz(_db: &Database) -> Arc<dyn AuthzPort> {
    Arc::new(PendingAuthz)
}

#[derive(Debug)]
struct PendingAuthz;

#[async_trait]
impl AuthzPort for PendingAuthz {
    async fn node_access(
        &self,
        _ctx: &RequestContext,
        _node: NodeId,
    ) -> Result<Option<Access>, AppError> {
        Err(not_wired("authorization"))
    }

    async fn drive_access(
        &self,
        _ctx: &RequestContext,
        _drive: DriveId,
    ) -> Result<Option<Access>, AppError> {
        Err(not_wired("authorization"))
    }

    async fn readable_drives(
        &self,
        _ctx: &RequestContext,
    ) -> Result<Vec<(DriveId, Access)>, AppError> {
        Err(not_wired("authorization"))
    }
}
