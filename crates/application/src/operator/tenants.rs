//! `GET /v1/operator/tenants` and `/tenants/{orgId}`, and the catalog reads of `rustdrive
//! admin tenant list|show` (K12, K13).

use std::collections::BTreeMap;

use rustdrive_domain::shard::{Placement, ShardId};
use rustdrive_domain::{OrgId, TenantId};

use super::moves::view_of_summary;
use super::types::{AuditSummary, TenantDetail, TenantPage, TenantRow, TenantSize};
use super::{OperatorContext, OperatorServices, TENANT_MOVES, shards_failed, undetermined};
use crate::error::AppError;
use crate::ports::operator_catalog::{MoveSummary, PlacementFilter};
use crate::ports::page::{Page, PageRequest};
use crate::tenancy::reports::{AuditState, PartialReport, TenantUsage};

/// One page of placements with each tenant's storage (from its shard) and routing-key counts.
pub async fn tenants(
    s: &OperatorServices,
    op: &OperatorContext,
    filter: &PlacementFilter,
    page: &PageRequest,
) -> Result<TenantPage, AppError> {
    let key = format!(
        "tenants|{:?}|{:?}|{}|{:?}",
        filter.shard, filter.state, page.limit, page.after
    );
    s.cache
        .get_or_load(key, load_page(s, op, filter, page))
        .await
}

async fn load_page(
    s: &OperatorServices,
    op: &OperatorContext,
    filter: &PlacementFilter,
    page: &PageRequest,
) -> Result<TenantPage, AppError> {
    let found = placements(s, op, filter, page).await?;
    let ids: Vec<TenantId> = found.items.iter().map(|p| p.tenant).collect();
    let routes = s.catalog.route_counts(&ids).await.map_err(undetermined)?;
    let usage = s
        .ask_each(by_shard(&found.items), |reports, tenants| async move {
            reports.usage_of(&tenants).await
        })
        .await;
    let sizes = sizes(&usage);
    let tenants = found
        .items
        .into_iter()
        .map(|p| TenantRow {
            size: sizes.get(&p.tenant).cloned(),
            routes: routes.get(&p.tenant).copied().unwrap_or_default(),
            tenant: p.tenant,
            org: p.org,
            shard: p.shard,
            epoch: p.epoch,
            state: p.state,
        })
        .collect();
    Ok(TenantPage {
        generated_at: s.clock.now(),
        tenants,
        next: found.next,
        shards_failed: shards_failed(&usage.failed),
    })
}

/// One page of placements from the catalog alone (`rustdrive admin tenant list`).
pub async fn placements(
    s: &OperatorServices,
    _op: &OperatorContext,
    filter: &PlacementFilter,
    page: &PageRequest,
) -> Result<Page<Placement>, AppError> {
    s.catalog
        .placements_page(filter, page)
        .await
        .map_err(undetermined)
}

/// `org`'s placement and its moves, newest first, at most `moves`, from the catalog alone
/// (`rustdrive admin tenant show`). 404 when the organization has no placement.
pub async fn placement(
    s: &OperatorServices,
    _op: &OperatorContext,
    org: &OrgId,
    moves: u16,
) -> Result<(Placement, Vec<MoveSummary>), AppError> {
    let placement = s
        .directory
        .by_org(org)
        .await
        .map_err(undetermined)?
        .ok_or_else(AppError::not_found)?;
    let moves = s
        .catalog
        .moves_of(placement.tenant, moves)
        .await
        .map_err(undetermined)?;
    Ok((placement, moves))
}

/// `org`'s placement with its storage, audit state and moves. 404 when the organization has
/// no placement, the same for every operator.
pub async fn tenant(
    s: &OperatorServices,
    op: &OperatorContext,
    org: &OrgId,
) -> Result<TenantDetail, AppError> {
    let key = format!("tenant|{}", org.as_str());
    s.cache.get_or_load(key, load_tenant(s, op, org)).await
}

async fn load_tenant(
    s: &OperatorServices,
    op: &OperatorContext,
    org: &OrgId,
) -> Result<TenantDetail, AppError> {
    let (p, moves) = placement(s, op, org, TENANT_MOVES).await?;
    let on_shard = vec![(p.shard.clone(), vec![p.tenant])];
    let (usage, audit) = futures::join!(
        s.ask_each(on_shard.clone(), |reports, tenants| async move {
            reports.usage_of(&tenants).await
        }),
        s.ask_each(on_shard, |reports, tenants| async move {
            reports.audit_states_of(&tenants).await
        }),
    );
    let org_of = |_: TenantId| Some(p.org.clone());
    Ok(TenantDetail {
        generated_at: s.clock.now(),
        size: sizes(&usage).get(&p.tenant).cloned(),
        audit: audit_of(&audit, p.tenant),
        moves: moves
            .into_iter()
            .map(|m| view_of_summary(m, org_of))
            .collect(),
        shards_failed: shards_failed(usage.failed.iter().chain(&audit.failed)),
        tenant: p.tenant,
        org: p.org,
        short_id: p.short_id,
        shard: p.shard,
        epoch: p.epoch,
        state: p.state,
    })
}

/// The tenants of `placements` grouped by the shard their placement names.
pub(super) fn by_shard(placements: &[Placement]) -> Vec<(ShardId, Vec<TenantId>)> {
    let mut groups: BTreeMap<ShardId, Vec<TenantId>> = BTreeMap::new();
    for p in placements {
        groups.entry(p.shard.clone()).or_default().push(p.tenant);
    }
    groups.into_iter().collect()
}

fn sizes(report: &PartialReport<TenantUsage>) -> BTreeMap<TenantId, TenantSize> {
    report
        .answered
        .iter()
        .flat_map(|(_, rows)| rows)
        .map(|u| {
            let size = TenantSize {
                bytes: u.bytes,
                blobs: u.blobs,
                quota_bytes: u.quota_bytes,
                quota: u.quota.clone(),
            };
            (u.tenant, size)
        })
        .collect()
}

fn audit_of(report: &PartialReport<AuditState>, tenant: TenantId) -> Option<AuditSummary> {
    let state = report
        .answered
        .iter()
        .flat_map(|(_, rows)| rows)
        .find(|a| a.tenant == tenant)?;
    Some(AuditSummary {
        head_seq: state.head_seq,
        verified_seq: state.verified_seq,
        verified_at: state.verified_at,
        status: state.status.clone(),
        failed_seq: state.failed_seq,
    })
}
