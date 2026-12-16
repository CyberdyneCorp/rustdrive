//! What `rustdrive admin retention status` and `admin hold list` read (retention R9, R20).
//! Operators act through the database, without a caller, so nothing here is authorized, and
//! nothing here writes: holds are placed and lifted only by a person with
//! `drive.admin.legal_hold`.

use rustdrive_domain::{OrgId, TenantId, Timestamp};

use super::{AutomaticDeletion, Stopped};
use crate::error::AppError;
use crate::ports::HoldSummary;
use crate::ports::page::PageRequest;
use crate::uow::{Tx, UnitOfWork};

/// Rows per read.
pub(super) const PAGE: u16 = 500;

/// One shard's automatic deletion, as this process finds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShardStatus {
    /// Why a worker with this configuration would delete nothing; `None` when it would. A
    /// database clock that went back shows only in the worker that saw it
    /// ([`Stopped::ClockWentBack`]).
    pub stopped: Option<Stopped>,
    pub database_time: Timestamp,
    /// Holds not lifted, over the shard's tenants.
    pub active_holds: u64,
}

/// Reads the shard behind `switch` and `uow`.
pub async fn status(
    switch: &AutomaticDeletion,
    uow: &dyn UnitOfWork,
) -> Result<ShardStatus, AppError> {
    let stopped = switch.stopped().await?;
    let mut tx = uow.begin().await?;
    Ok(ShardStatus {
        stopped,
        database_time: tx.retention_due().database_time().await?,
        active_holds: tx.retention_due().active_holds().await?,
    })
}

/// The holds of `org`'s tenant, newest first; lifted ones too without `active_only`. An unknown
/// organization is `not_found`.
pub async fn holds(
    uow: &dyn UnitOfWork,
    org: &OrgId,
    active_only: bool,
) -> Result<Vec<HoldSummary>, AppError> {
    let mut tx = uow.begin().await?;
    let tenant = tenant_of(tx.as_mut(), org).await?;
    all_holds(tx.as_mut(), tenant, active_only).await
}

pub(super) async fn tenant_of(tx: &mut dyn Tx, org: &OrgId) -> Result<TenantId, AppError> {
    let tenant = tx.tenants().find_by_org(org).await?;
    Ok(tenant.ok_or_else(AppError::not_found)?.id)
}

pub(super) async fn all_holds(
    tx: &mut dyn Tx,
    tenant: TenantId,
    active_only: bool,
) -> Result<Vec<HoldSummary>, AppError> {
    let mut holds = Vec::new();
    let mut next = Some(PageRequest::first(PAGE));
    while let Some(page) = next {
        let found = tx.legal_holds().list(tenant, active_only, &page).await?;
        holds.extend(found.items);
        next = found.next.map(|cursor| PageRequest::after(cursor, PAGE));
    }
    Ok(holds)
}
