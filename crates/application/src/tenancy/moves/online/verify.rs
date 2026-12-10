//! `verifying` of an online move, under the fence (L9, L15 pass 2): the subscription is
//! disabled at the marker, the source fenced, so both shards hold the same rows of the tenant.
//!
//! Checked here: equal migration sets (no DDL ran during the move), the replication healthy
//! with every table `ready`, the audit chain heads equal, and per table either the row counts
//! (`incremental`) or the fenced move's count and checksum (`full`, chosen for small tenants or
//! with `--verify full`). The incremental mode adds the rest of pass 2: the chunks pass 1 left
//! unresolved compared again, the rows of `move_applied_keys` compared one by one with the
//! source, the audit chain's tail after pass 1's head equal on both shards, and every event
//! above `verified_seq`, or above the lowest event applied since tracking started when that is
//! lower (a late commit), `moved_in`. Its cost follows the changes since pass 1, not the tenant.
//! A mismatch aborts with the report, naming each table that differs; the fence budget
//! unfences.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::final_sync::{over_budget, unfence, within_budget};
use super::{Replication, pass1, unhealthy};
use crate::ports::move_verifier::KeyRange;
use crate::ports::tenant_moves::{MoveStep, StepChange, TenantMove, VerifyMode};
use crate::ports::tenant_replicator::{AppliedKey, ReplicatedMove};
use crate::tenancy::moves::machine::{Ctx, Outcome, StepError, hex};

/// Keys compared per call.
const KEYS_PER_CALL: usize = 1_000;
/// The audit chain's table.
const AUDIT: &str = "audit_log";
/// The table whose rows must arrive `moved_in` (L8).
const EVENTS: &str = "events";

/// What verification found: the report and what differs.
#[derive(Debug, Default)]
struct Findings {
    tables: Vec<Value>,
    differ: Vec<String>,
    applied_tables: usize,
    applied_rows: usize,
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
    let pass2 = match m.verify_mode {
        VerifyMode::Full => Value::Null,
        VerifyMode::Incremental => since_pass1(ctx, m, &mut findings).await?,
    };
    let report = json!({
        "mode": m.verify_mode.as_str(),
        "tables": findings.tables,
        "audit_head": audit,
        "pass2": pass2,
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

/// The incremental checks beyond the row counts (L15 pass 2); their report.
async fn since_pass1(
    ctx: &Ctx<'_>,
    m: &TenantMove,
    findings: &mut Findings,
) -> Result<Value, StepError> {
    let pass = Replication::of(m).pass1;
    for pending in &pass.unresolved {
        if !pass1::matches_under_fence(ctx, m, pending).await? {
            findings.differ.push(pending.table.clone());
        }
    }
    let replicator = &ctx.deps.replicator;
    let applied = replicator.applied_keys(&ReplicatedMove::of(m)).await?;
    let moved_in_after = moved_in_floor(pass.verified_seq, &applied);
    for (table, keys) in by_table(applied) {
        compare_rows(ctx, m, &table, &keys, findings).await?;
    }
    let tail = compare_audit_tail(ctx, m, pass.audit_seq, findings).await?;
    let verifier = &ctx.deps.verifier;
    let not_moved_in = verifier
        .not_moved_in(&m.to, m.tenant, moved_in_after, None)
        .await?;
    if not_moved_in > 0 {
        findings.differ.push(format!(
            "events ({not_moved_in} above seq {} not moved_in)",
            moved_in_after.unwrap_or(0)
        ));
    }
    Ok(json!({
        "rechecked_chunks": pass.unresolved.len(),
        "applied_tables": findings.applied_tables,
        "applied_rows": findings.applied_rows,
        "audit_tail_rows": tail,
        "verified_seq": pass.verified_seq,
        "moved_in_after": moved_in_after,
        "not_moved_in": not_moved_in,
    }))
}

/// The `seq` pass 2 checks `moved_in` above: pass 1's `verified_seq`, or lower when an event
/// at or below it was applied after tracking started. Event numbers come from a sequence, so
/// an event can commit (and be applied) after pass 1 checked its number's range; every such
/// event is in `move_applied_keys`. `None` (every event) when pass 1 compared no event.
fn moved_in_floor(verified_seq: Option<i64>, applied: &[AppliedKey]) -> Option<i64> {
    let verified = verified_seq?;
    let late = applied
        .iter()
        .filter(|k| k.table == EVENTS)
        .filter_map(|k| k.key.get("seq")?.as_i64())
        .min();
    Some(late.map_or(verified, |seq| verified.min(seq.saturating_sub(1))))
}

fn by_table(applied: Vec<AppliedKey>) -> BTreeMap<String, Vec<Value>> {
    let mut tables: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for key in applied {
        tables.entry(key.table).or_default().push(key.key);
    }
    tables
}

/// The applied rows of `table` (`keys`) compared with the source, a batch at a time: a row
/// present on one shard is present and equal on the other.
async fn compare_rows(
    ctx: &Ctx<'_>,
    m: &TenantMove,
    table: &str,
    keys: &[Value],
    findings: &mut Findings,
) -> Result<(), StepError> {
    let verifier = &ctx.deps.verifier;
    findings.applied_tables += 1;
    findings.applied_rows += keys.len();
    for batch in keys.chunks(KEYS_PER_CALL) {
        let source = verifier
            .row_digests(&m.from, m.tenant, table, batch)
            .await?;
        let copied = verifier.row_digests(&m.to, m.tenant, table, batch).await?;
        if source != copied {
            findings.differ.push(table.to_owned());
            return Ok(());
        }
    }
    Ok(())
}

/// The audit chain after pass 1's head equal on both shards (the heads are compared too), so
/// the destination's tail is the source's; returns the tail's length.
async fn compare_audit_tail(
    ctx: &Ctx<'_>,
    m: &TenantMove,
    head: Option<i64>,
    findings: &mut Findings,
) -> Result<u64, StepError> {
    if !ctx.deps.mover.tables().iter().any(|t| t == AUDIT) {
        return Ok(0);
    }
    let tenant = m.tenant.as_uuid().to_string();
    let range = KeyRange {
        after: head.map(|seq| json!({"tenant_id": tenant, "seq": seq})),
        through: None,
    };
    let verifier = &ctx.deps.verifier;
    let source = verifier
        .chunk(&m.from, m.tenant, AUDIT, &range, None)
        .await?;
    let copied = verifier.chunk(&m.to, m.tenant, AUDIT, &range, None).await?;
    if !pass1::same(&source, &copied) {
        findings.differ.push(format!("{AUDIT} tail"));
    }
    Ok(source.rows)
}
