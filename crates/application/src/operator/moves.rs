//! `GET /v1/operator/moves` and `/moves/{moveId}`: tenant moves with their mode's step
//! sequence (K12).
//!
//! A move's raw records never leave here. `verification` is reduced to table counts and
//! `replication` to the online move's sync restarts and pass-1 chunks: the replication record
//! names publications, subscriptions and slots, and pass 1's checkpoints hold primary-key values
//! of tenant rows. The lease owner (a node name) becomes `lease_held`.

use rustdrive_domain::shard::{MoveMode, MoveStep};
use rustdrive_domain::{OrgId, TenantId};
use serde_json::Value;

use super::types::{MoveDetail, MovePage, MoveView, VerificationSummary};
use super::{OperatorContext, OperatorServices, bounded, undetermined};
use crate::error::AppError;
use crate::ports::operator_catalog::{MoveListing, MoveSummary};
use crate::ports::page::PageRequest;
use crate::ports::tenant_moves::{MoveId, TenantMove};

/// One page of moves, newest first.
pub async fn moves(
    s: &OperatorServices,
    _op: &OperatorContext,
    listing: MoveListing,
    page: &PageRequest,
) -> Result<MovePage, AppError> {
    let key = format!("moves|{}|{}|{:?}", listing.as_str(), page.limit, page.after);
    let load = async {
        let found = s
            .catalog
            .moves_page(listing, page)
            .await
            .map_err(undetermined)?;
        Ok(MovePage {
            generated_at: s.clock.now(),
            moves: found
                .items
                .into_iter()
                .map(|m| {
                    let org = m.org.clone();
                    view_of_summary(m, |_| org)
                })
                .collect(),
            next: found.next,
        })
    };
    s.cache.get_or_load(key, load).await
}

/// One move with its verification summary. 404 for an unknown move, the same for every
/// operator.
pub async fn move_detail(
    s: &OperatorServices,
    _op: &OperatorContext,
    id: MoveId,
) -> Result<MoveDetail, AppError> {
    let key = format!("move|{id}");
    let load = async {
        let m = s
            .catalog
            .move_by_id(id)
            .await
            .map_err(undetermined)?
            .ok_or_else(AppError::not_found)?;
        let org = s
            .directory
            .placement(m.tenant)
            .await
            .map_err(undetermined)?
            .map(|p| p.org);
        Ok(detail(s, m, org))
    };
    s.cache.get_or_load(key, load).await
}

fn detail(s: &OperatorServices, m: TenantMove, org: Option<OrgId>) -> MoveDetail {
    let online = m.mode == MoveMode::Online;
    let replication = m.replication.as_ref().filter(|_| online);
    MoveDetail {
        generated_at: s.clock.now(),
        fenced_at: m.fenced_at,
        force: m.force,
        lease_held: m.lease_owner.is_some(),
        started_by: bounded(&m.started_by),
        verification: m.verification.as_ref().and_then(verification_summary),
        sync_restarts: replication.map(sync_restarts),
        pass1_chunks: replication.map(pass1_chunks),
        view: view_of_move(m, org),
    }
}

/// The count of tables the verifying step compared and of those that differ, from its
/// per-table `matches`; `None` before the step recorded anything.
pub(super) fn verification_summary(report: &Value) -> Option<VerificationSummary> {
    let tables = report.get("tables")?.as_array()?;
    let differing = tables.iter().filter(|t| t["matches"] != true).count();
    Some(VerificationSummary {
        tables_checked: tables.len() as u64,
        tables_differing: differing as u64,
    })
}

fn sync_restarts(replication: &Value) -> u32 {
    replication
        .get("sync_restarts")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0)
}

fn pass1_chunks(replication: &Value) -> u64 {
    replication
        .get("pass1")
        .and_then(|p| p.get("chunks"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

fn view_of_move(m: TenantMove, org: Option<OrgId>) -> MoveView {
    MoveView {
        id: m.id,
        tenant: m.tenant,
        org,
        steps: MoveStep::sequence(m.mode),
        step_index: m.step.index_in(m.mode),
        from: m.from,
        to: m.to,
        mode: m.mode,
        verify_mode: m.verify_mode,
        step: m.step,
        started_at: m.started_at,
        step_started_at: m.step_started_at,
        finished_at: m.finished_at,
        fence_attempts: m.fence_attempts,
        estimate_seconds: m.estimate_seconds,
        abort_requested: m.abort_requested,
        error: m.error.as_deref().map(bounded),
    }
}

/// A listed move as an answer, its organization from `org_of`.
pub(super) fn view_of_summary(
    m: MoveSummary,
    org_of: impl FnOnce(TenantId) -> Option<OrgId>,
) -> MoveView {
    MoveView {
        org: org_of(m.tenant),
        id: m.id,
        tenant: m.tenant,
        steps: MoveStep::sequence(m.mode),
        step_index: m.step.index_in(m.mode),
        from: m.from,
        to: m.to,
        mode: m.mode,
        verify_mode: m.verify_mode,
        step: m.step,
        started_at: m.started_at,
        step_started_at: m.step_started_at,
        finished_at: m.finished_at,
        fence_attempts: m.fence_attempts,
        estimate_seconds: m.estimate_seconds,
        abort_requested: m.abort_requested,
        error: m.error.as_deref().map(bounded),
    }
}
