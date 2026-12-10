//! `post_verifying` and `cleanup_pending` of an online move (L11, L15 pass 3).
//!
//! `post_verifying` first drops the source's side of the replication (walsender, main and
//! table-sync slots, publication), so the source stops retaining WAL whatever pass 3 takes.
//! Then pass 3 compares, table by table, the phase-8 checksum of the destination as of
//! cut-over (the snapshot `cutting_over` exported just before the destination became
//! `active`, so no new write is in it) with the source's, which is `departed` and no longer
//! changes. It is exact, and off the fence. It is bounded by
//! `move.online.post_verify_timeout_seconds` from the export (the snapshot holds back the
//! destination's vacuum meanwhile); a pass that runs out of time, or finds the snapshot gone
//! (the process holding it stopped), records `incomplete`. A move verified in full under the
//! fence skips it.
//!
//! The outcome is recorded under `post_verify` in `tenant_moves.verification` and counted in
//! [`POST_VERIFY`]. A mismatch cannot undo the cut-over: it names the tables, logs an error
//! (the alert fires on the counter) and holds the source rows (`source_held`): the move stays
//! in `cleanup_pending` past the retention, `tenants.departed_purge` leaves the tenant's rows
//! on the source ([`source_held`]) and a new move of the tenant is refused, until an operator
//! releases them (`rustdrive admin tenant move-release-source`, after repairing the
//! destination).

use std::time::Duration;

use serde_json::{Value, json};

use super::Replication;
use crate::ports::tenant_moves::{MoveStep, StepChange, TenantMove, VerifyMode};
use crate::ports::tenant_replicator::ReplicationSide;
use crate::tenancy::moves::cutover;
use crate::tenancy::moves::machine::{Ctx, Outcome, StepError};

/// `rustdrive_tenant_move_post_verify_total{result}`: how verification pass 3 ended
/// (`matched`, `mismatch`, `incomplete`, or `skipped` for a move verified in full).
pub const POST_VERIFY: &str = "rustdrive_tenant_move_post_verify_total";

/// The destination's snapshot exported at cut-over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::tenancy::moves) struct Snapshot {
    pub name: String,
    /// When it was exported (unix seconds): pass 3 ends `post_verify_timeout` after it.
    pub at: i64,
}

impl Snapshot {
    pub fn of(value: &Value) -> Option<Self> {
        Some(Self {
            name: value.get("name")?.as_str()?.to_owned(),
            at: value.get("at")?.as_i64()?,
        })
    }

    pub fn to_value(&self) -> Value {
        json!({"name": self.name, "at": self.at})
    }
}

/// How pass 3 ended.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Pass3 {
    Matched,
    /// The tables that differ.
    Mismatch(Vec<String>),
    /// Why the comparison did not finish.
    Incomplete(String),
    /// Verified in full under the fence.
    Skipped,
}

impl Pass3 {
    fn label(&self) -> &'static str {
        match self {
            Self::Matched => "matched",
            Self::Mismatch(_) => "mismatch",
            Self::Incomplete(_) => "incomplete",
            Self::Skipped => "skipped",
        }
    }

    fn report(&self, snapshot: Option<&Snapshot>) -> Value {
        let (tables, reason) = match self {
            Self::Mismatch(tables) => (tables.clone(), None),
            Self::Incomplete(reason) => (Vec::new(), Some(reason.clone())),
            Self::Matched | Self::Skipped => (Vec::new(), None),
        };
        json!({
            "result": self.label(),
            "tables": tables,
            "reason": reason,
            "snapshot": snapshot.map(|s| s.name.clone()),
            "source_held": matches!(self, Self::Mismatch(_)),
        })
    }
}

/// Whether `m` holds its source rows after a pass-3 mismatch: unfinished, with
/// `verification.post_verify.source_held` set (cleared by an operator's release).
pub fn source_held(m: &TenantMove) -> bool {
    let held = m
        .verification
        .as_ref()
        .and_then(|v| v.pointer("/post_verify/source_held"))
        .and_then(Value::as_bool);
    !m.step.is_finished() && held == Some(true)
}

pub(super) async fn post_verify(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    ctx.hold(m).await?;
    ctx.deps
        .replicator
        .teardown(&m.from, ReplicationSide::Source, m.id)
        .await?;
    let snapshot = Replication::of(m).snapshot;
    let pass3 = match m.verify_mode {
        VerifyMode::Full => Pass3::Skipped,
        VerifyMode::Incremental => bounded(ctx, m, snapshot.as_ref()).await?,
    };
    ctx.deps.verifier.release_snapshot(m.id).await;
    metrics::counter!(POST_VERIFY, "result" => pass3.label()).increment(1);
    log(m, &pass3);
    let mut verification = m.verification.clone().unwrap_or_else(|| json!({}));
    if let Some(fields) = verification.as_object_mut() {
        fields.insert("post_verify".to_owned(), pass3.report(snapshot.as_ref()));
    }
    let retention = ctx.settings.source_retention;
    Ok(Outcome::To(StepChange {
        verification: Some(verification),
        run_after: Some(ctx.now() + retention),
        ..StepChange::to(MoveStep::CleanupPending)
    }))
}

fn log(m: &TenantMove, pass3: &Pass3) {
    match pass3 {
        Pass3::Mismatch(tables) => log_mismatch(m, tables),
        Pass3::Incomplete(reason) => log_incomplete(m, reason),
        Pass3::Matched | Pass3::Skipped => {}
    }
}

fn log_mismatch(m: &TenantMove, tables: &[String]) {
    tracing::error!(
        move_id = %m.id, tenant = %m.tenant, from = %m.from, to = %m.to,
        tables = %tables.join(", "),
        "verification after cut-over found tables that differ from the source; the source \
         rows are kept until an operator releases them"
    );
}

fn log_incomplete(m: &TenantMove, reason: &str) {
    tracing::warn!(
        move_id = %m.id, tenant = %m.tenant, reason = %reason,
        "verification after cut-over did not finish"
    );
}

/// Pass 3 within what is left of `post_verify_timeout` since the snapshot's export.
async fn bounded(
    ctx: &Ctx<'_>,
    m: &TenantMove,
    snapshot: Option<&Snapshot>,
) -> Result<Pass3, StepError> {
    let timeout = ctx.settings.online.post_verify_timeout;
    let Some(snapshot) = snapshot else {
        return Ok(Pass3::Incomplete(
            "no snapshot of the destination was exported at cut-over".to_owned(),
        ));
    };
    let spent = ctx.now().unix_timestamp().saturating_sub(snapshot.at);
    let left = timeout.saturating_sub(Duration::from_secs(spent.max(0).unsigned_abs()));
    let out_of_time = || {
        Pass3::Incomplete(format!(
            "not finished within move.online.post_verify_timeout_seconds ({} s)",
            timeout.as_secs()
        ))
    };
    if left.is_zero() {
        return Ok(out_of_time());
    }
    match tokio::time::timeout(left, compare(ctx, m)).await {
        Ok(done) => done,
        Err(_elapsed) => Ok(out_of_time()),
    }
}

/// Every table's checksum on the destination's snapshot against the source's.
async fn compare(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Pass3, StepError> {
    let deps = ctx.deps;
    let mut differ = Vec::new();
    for table in deps.mover.tables() {
        ctx.hold(m).await?;
        let copied = deps
            .verifier
            .snapshot_checksum(&m.to, m.id, m.tenant, &table)
            .await?;
        let Some(copied) = copied else {
            return Ok(Pass3::Incomplete(
                "the snapshot exported at cut-over is no longer held (the process holding it \
                 stopped)"
                    .to_owned(),
            ));
        };
        let source = deps.mover.checksum(&m.from, m.tenant, &table).await?;
        if source != copied {
            differ.push(table);
        }
    }
    Ok(if differ.is_empty() {
        Pass3::Matched
    } else {
        Pass3::Mismatch(differ)
    })
}

/// `cleanup_pending`: the fenced move's (`done` once the retention passed), except that a
/// move holding its source rows rests another retention at a time until it is released.
pub(super) fn cleanup(ctx: &Ctx<'_>, m: &TenantMove) -> Outcome {
    if source_held(m) {
        return Outcome::Defer(ctx.settings.source_retention);
    }
    cutover::cleanup(ctx, m)
}
