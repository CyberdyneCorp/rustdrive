//! `verifying` of an online move, under the fence (L9, L15 pass 2): the subscription is
//! disabled at the marker, the source fenced, so both shards hold the same rows of the tenant.
//!
//! Checked here: equal migration sets (no DDL ran during the move), the replication healthy
//! with every table `ready`, the audit chain heads equal, and per table either the row counts
//! (`incremental`) or the fenced move's count and checksum (`full`, chosen for small tenants or
//! with `--verify full`). W2-VERIFY adds the rest of pass 2 to the incremental mode: the rows of
//! `move_applied_keys` compared with the source, the audit tail since pass 1 and `moved_in`
//! above `verified_seq`. A mismatch aborts with the report; the fence budget unfences.

use serde_json::{Value, json};

use super::final_sync::{over_budget, unfence, within_budget};
use super::unhealthy;
use crate::ports::tenant_moves::{MoveStep, StepChange, TenantMove, VerifyMode};
use crate::ports::tenant_replicator::ReplicatedMove;
use crate::tenancy::moves::machine::{Ctx, Outcome, StepError, hex};

/// What verification found: the report and what differs.
#[derive(Debug, Default)]
struct Findings {
    tables: Vec<Value>,
    differ: Vec<String>,
}

pub(super) async fn verify(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    ctx.hold(m).await?;
    match within_budget(ctx, m, check(ctx, m)).await? {
        // Verified, but cut-over would start past the budget.
        Some(Outcome::To(_)) if over_budget(ctx, m) => unfence(ctx, m).await,
        Some(outcome) => Ok(outcome),
        None => unfence(ctx, m).await,
    }
}

/// The checks, bounded as a whole by what is left of the fence budget: the step's outcome.
async fn check(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    if let Some(reason) = replication_failure(ctx, m).await? {
        return Ok(Outcome::abort(reason));
    }
    let mut findings = Findings::default();
    for table in ctx.deps.mover.tables() {
        compare_table(ctx, m, &table, &mut findings).await?;
    }
    let audit = compare_audit_heads(ctx, m, &mut findings).await?;
    let report = json!({
        "mode": m.verify_mode.as_str(),
        "tables": findings.tables,
        "audit_head": audit,
    });
    if !findings.differ.is_empty() {
        return Ok(Outcome::Abort {
            reason: format!("verification failed: {}", findings.differ.join(", ")),
            verification: Some(report),
        });
    }
    Ok(Outcome::To(StepChange {
        verification: Some(report),
        ..StepChange::to(MoveStep::CuttingOver)
    }))
}

/// Why the move cannot cut over whatever the rows say: different migrations, a replication
/// failure, or a table that is not `ready`.
async fn replication_failure(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Option<String>, StepError> {
    let control = &ctx.deps.control;
    if control.migrations(&m.from).await? != control.migrations(&m.to).await? {
        return Ok(Some(
            "the shards' migrations changed during the move".to_owned(),
        ));
    }
    let progress = ctx.deps.replicator.progress(&ReplicatedMove::of(m)).await?;
    if let Some(reason) = unhealthy(ctx, m, &progress) {
        return Ok(Some(reason));
    }
    Ok((!progress.all_ready()).then(|| "a published table is not ready".to_owned()))
}

/// Compares one table on both shards, by count or, in full, by count and checksum.
async fn compare_table(
    ctx: &Ctx<'_>,
    m: &TenantMove,
    table: &str,
    findings: &mut Findings,
) -> Result<(), StepError> {
    let deps = ctx.deps;
    let entry = match m.verify_mode {
        VerifyMode::Full => {
            let source = deps.mover.checksum(&m.from, m.tenant, table).await?;
            let copied = deps.mover.checksum(&m.to, m.tenant, table).await?;
            json!({
                "table": table, "rows": source.rows, "digest": source.digest,
                "copied_rows": copied.rows, "matches": source == copied,
            })
        }
        VerifyMode::Incremental => {
            let tables = [table.to_owned()];
            let source = deps.control.row_count(&m.from, m.tenant, &tables).await?;
            let copied = deps.control.row_count(&m.to, m.tenant, &tables).await?;
            json!({
                "table": table, "rows": source, "copied_rows": copied,
                "matches": source == copied,
            })
        }
    };
    if entry["matches"] != true {
        findings.differ.push(table.to_owned());
    }
    findings.tables.push(entry);
    Ok(())
}

async fn compare_audit_heads(
    ctx: &Ctx<'_>,
    m: &TenantMove,
    findings: &mut Findings,
) -> Result<Value, StepError> {
    let control = &ctx.deps.control;
    let head = control.audit_head(&m.from, m.tenant).await?;
    let copied = control.audit_head(&m.to, m.tenant).await?;
    let matches = head == copied;
    if !matches {
        findings.differ.push("audit chain head".to_owned());
    }
    Ok(json!({
        "seq": head.as_ref().map(|h| h.seq),
        "hash": head.as_ref().map(|h| hex(&h.hash)),
        "matches": matches,
    }))
}
