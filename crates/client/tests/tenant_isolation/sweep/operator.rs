//! The operator API (tui-console K11) as an outsider: tenant B's admin holds no
//! `drive.operator.read`, so every call is 403 `forbidden` (mallory, without the admin scope,
//! gets 403 `insufficient_scope` first), and no answer names tenant A.

use rustdrive_client::types::operator::{
    OperatorMovesQuery, OperatorSnapshotsQuery, OperatorTenantsQuery, OperatorUsageQuery,
};
use uuid::Uuid;

use super::{Attacker, Case, admin, not_found};
use crate::tenant_a::TenantA;

/// An operator case: needs the admin scope, and 403 `forbidden` is the expected answer.
fn operator(mut case: Case) -> Case {
    case.permission = true;
    admin(case)
}

impl Attacker {
    pub(super) async fn operator(&self, a: &TenantA) -> Vec<Case> {
        let c = &self.c;
        vec![
            operator(not_found(
                "getOperatorOverview",
                "installation",
                c.operator_overview().await,
            )),
            operator(not_found(
                "listOperatorShards",
                "installation",
                c.operator_shards().await,
            )),
            operator(not_found(
                "listOperatorTenants",
                "installation",
                c.operator_tenants(&OperatorTenantsQuery::default()).await,
            )),
            operator(not_found(
                "getOperatorTenant",
                "A's organization",
                c.operator_tenant(&a.tenant.to_string()).await,
            )),
            operator(not_found(
                "listOperatorMoves",
                "installation",
                c.operator_moves(&OperatorMovesQuery::default()).await,
            )),
            operator(not_found(
                "getOperatorMove",
                "a move",
                c.operator_move(Uuid::now_v7()).await,
            )),
            operator(not_found(
                "getOperatorUsage",
                "installation",
                c.operator_usage(&OperatorUsageQuery::default()).await,
            )),
            operator(not_found(
                "getOperatorUsageSnapshots",
                "A's organization",
                c.operator_usage_snapshots(&OperatorSnapshotsQuery {
                    org: Some(a.tenant.to_string()),
                    ..OperatorSnapshotsQuery::default()
                })
                .await,
            )),
            operator(not_found(
                "getOperatorJobs",
                "installation",
                c.operator_jobs().await,
            )),
        ]
    }
}
