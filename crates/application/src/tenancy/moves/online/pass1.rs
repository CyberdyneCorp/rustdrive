//! Verification pass 1 of an online move (L15), in `catching_up`, before the fence: the
//! phase-8 checksum of every published table in key-range chunks of
//! `move.online.verify_chunk_rows` on both shards, while the tenant keeps writing.
//!
//! For each chunk the mover reads the source chunk (which fixes the chunk's key range), then
//! the source's WAL position, then whether the destination applied everything up to that
//! position, then the destination's rows in the same range. A chunk that differs is kept
//! (`unresolved`) and compared again at most once per `move.online` recheck: it is resolved
//! once it matches. A difference seen while the destination had applied past that position,
//! with the source's rows of the range unchanged when read again afterwards, is *settled*: no
//! write in flight explains it. While a chunk with a settled difference is unresolved the
//! move does not fence (it is deferred to the next recheck), and [`SETTLED_LIMIT`] settled
//! differences of one chunk abort the move naming its table, so a wrong filter or a type
//! mismatch fails here, while nothing is at stake. Chunks that differed only while the
//! destination was behind may still be unresolved at the fence: they are compared again under
//! it, where nothing changes (pass 2, `verify`). A table missing on either shard fails its
//! first chunk, which aborts the move.
//!
//! The walk is recorded after every few chunks (`tenant_moves.replication`, `pass1`), so a
//! move resumed on another node or after an unfence continues where it stopped. Pass 1 also
//! records the source's audit head when it starts (pass 2 checks the chain's tail from there)
//! and the highest event `seq` it compared (`verified_seq`), and checks that every replicated
//! event up to it is `moved_in`. An event numbered up to `verified_seq` can still commit
//! later (sequence order is not commit order): it is applied after tracking started, so pass 2
//! checks it through `move_applied_keys`. A move verified in full skips pass 1.

use serde_json::{Value, json};

use super::{COPIED_UNDER_FENCE, Replication};
use crate::error::{AppError, ErrorCode};
use crate::ports::move_verifier::{Chunk, KeyRange};
use crate::ports::tenant_moves::{StepChange, TenantMove, VerifyMode};
use crate::ports::tenant_replicator::ReplicatedMove;
use crate::tenancy::moves::machine::{Ctx, Outcome, StepError};

/// Settled differences of one chunk that abort the move.
pub(super) const SETTLED_LIMIT: u32 = 3;
/// Chunks compared before the walk's progress is recorded.
const CHUNKS_PER_RECORD: u32 = 16;

/// A chunk that differed, to compare again.
#[derive(Debug, Clone, PartialEq)]
pub(in crate::tenancy::moves) struct Pending {
    pub table: String,
    pub range: KeyRange,
    /// Differences seen with the destination caught up.
    pub settled: u32,
}

impl Pending {
    fn of(value: &Value) -> Option<Self> {
        Some(Self {
            table: value.get("table")?.as_str()?.to_owned(),
            range: KeyRange {
                after: value.get("after").filter(|v| !v.is_null()).cloned(),
                through: value.get("through").filter(|v| !v.is_null()).cloned(),
            },
            settled: value
                .get("settled")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(0),
        })
    }

    fn to_value(&self) -> Value {
        json!({
            "table": self.table, "after": self.range.after,
            "through": self.range.through, "settled": self.settled,
        })
    }
}

/// Pass 1's progress, as `tenant_moves.replication` records it under `pass1`.
#[derive(Debug, Clone, Default, PartialEq)]
pub(in crate::tenancy::moves) struct Pass1 {
    pub started: bool,
    /// The table being walked; `None` once every table was (when `started`).
    pub table: Option<String>,
    /// The last key compared in `table`.
    pub after: Option<Value>,
    /// The source's audit head when the pass started.
    pub audit_seq: Option<i64>,
    /// The highest event `seq` compared.
    pub verified_seq: Option<i64>,
    pub chunks: u64,
    pub unresolved: Vec<Pending>,
    /// When the unresolved chunks were last compared (unix seconds).
    pub retried_at: Option<i64>,
}

impl Pass1 {
    pub fn of(value: &Value) -> Self {
        let int = |key: &str| value.get(key).and_then(Value::as_i64);
        Self {
            started: value.get("started").and_then(Value::as_bool) == Some(true),
            table: value
                .get("table")
                .and_then(Value::as_str)
                .map(str::to_owned),
            after: value.get("after").filter(|v| !v.is_null()).cloned(),
            audit_seq: int("audit_seq"),
            verified_seq: int("verified_seq"),
            chunks: value.get("chunks").and_then(Value::as_u64).unwrap_or(0),
            unresolved: value
                .get("unresolved")
                .and_then(Value::as_array)
                .map(|list| list.iter().filter_map(Pending::of).collect())
                .unwrap_or_default(),
            retried_at: int("retried_at"),
        }
    }

    pub fn to_value(&self) -> Value {
        json!({
            "started": self.started, "table": self.table, "after": self.after,
            "audit_seq": self.audit_seq, "verified_seq": self.verified_seq,
            "chunks": self.chunks,
            "unresolved": self.unresolved.iter().map(Pending::to_value).collect::<Vec<_>>(),
            "retried_at": self.retried_at,
        })
    }

    /// Every table was walked.
    pub fn walked(&self) -> bool {
        self.started && self.table.is_none()
    }
}

/// The tables pass 1 walks: the published ones (the copied-under-fence tables change on the
/// source until the fence).
pub(super) fn tables(ctx: &Ctx<'_>) -> Vec<String> {
    let all = ctx.deps.mover.tables();
    all.into_iter()
        .filter(|t| !COPIED_UNDER_FENCE.contains(&t.as_str()))
        .collect()
}

/// Runs the next part of pass 1: `Some` outcome to record (progress, or an abort) or to
/// defer (a settled difference waits for its next comparison), `None` when the move may go
/// on to its lag samples.
pub(super) async fn advance(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Option<Outcome>, StepError> {
    if m.verify_mode == VerifyMode::Full {
        return Ok(None);
    }
    let mut state = Replication::of(m);
    let outcome = if state.pass1.walked() {
        retry_due(ctx, m, &mut state.pass1).await?
    } else {
        walk(ctx, m, &mut state.pass1).await?
    };
    if let Some(step) = outcome {
        return Ok(Some(step.unwrap_or_else(|| record(&state))));
    }
    let settled = state.pass1.unresolved.iter().any(|p| p.settled > 0);
    Ok(settled.then_some(Outcome::Defer(ctx.settings.online.recheck)))
}

/// `Some(None)`: record the progress; `Some(Some(abort))`: abort.
type Step = Option<Option<Outcome>>;

fn record(state: &Replication) -> Outcome {
    Outcome::To(StepChange {
        replication: Some(state.to_value()),
        ..StepChange::default()
    })
}

/// Walks up to [`CHUNKS_PER_RECORD`] chunks.
async fn walk(ctx: &Ctx<'_>, m: &TenantMove, pass: &mut Pass1) -> Result<Step, StepError> {
    let tables = tables(ctx);
    if !pass.started {
        let head = ctx.deps.control.audit_head(&m.from, m.tenant).await?;
        pass.audit_seq = head.map(|h| h.seq);
        pass.table = tables.first().cloned();
        pass.started = true;
    }
    for _ in 0..CHUNKS_PER_RECORD {
        let Some(table) = pass.table.clone() else {
            break;
        };
        ctx.hold(m).await?;
        let range = match next_chunk(ctx, m, pass, &table).await {
            Err(StepError::Failed(err)) if !err.is(ErrorCode::ShardUnavailable) => {
                return Ok(Some(Some(unreadable(&table, &err))));
            }
            other => other?,
        };
        if range.through.is_none() {
            pass.table = following(&tables, &table);
            pass.after = None;
        } else {
            pass.after.clone_from(&range.through);
        }
    }
    if pass.walked() {
        return Ok(Some(moved_in_below(ctx, m, pass).await?));
    }
    Ok(Some(None))
}

/// The abort of a chunk that could not be read (a table missing on a shard, a column whose
/// type differs): names the table and the database's reason.
fn unreadable(table: &str, err: &AppError) -> Outcome {
    let cause = std::error::Error::source(err).map_or_else(|| err.to_string(), ToString::to_string);
    Outcome::abort(format!(
        "verification pass 1 could not compare {table}: {cause}"
    ))
}

fn following(tables: &[String], table: &str) -> Option<String> {
    let at = tables.iter().position(|t| t == table)?;
    tables.get(at + 1).cloned()
}

/// Compares the chunk of `table` after the walk's position; returns its range (`through`
/// `None` for the table's last chunk).
async fn next_chunk(
    ctx: &Ctx<'_>,
    m: &TenantMove,
    pass: &mut Pass1,
    table: &str,
) -> Result<KeyRange, StepError> {
    let rows = ctx.settings.online.verify_chunk_rows.max(1);
    let open = KeyRange {
        after: pass.after.clone(),
        through: None,
    };
    let source = chunk(ctx, m, table, &open, Some(rows), true).await?;
    let range = KeyRange {
        after: pass.after.clone(),
        through: if source.rows < u64::from(rows) {
            None
        } else {
            source.last.clone()
        },
    };
    pass.chunks += 1;
    if table == "events"
        && let Some(seq) = source.last.as_ref().and_then(|k| k.get("seq")?.as_i64())
    {
        pass.verified_seq = Some(pass.verified_seq.map_or(seq, |v| v.max(seq)));
    }
    let mut pending = Pending {
        table: table.to_owned(),
        range: range.clone(),
        settled: 0,
    };
    if !compare(ctx, m, &mut pending, source).await? {
        pass.unresolved.push(pending);
    }
    Ok(range)
}

/// Compares `pending` given its source chunk, read just before: `true` when the destination
/// holds the same rows. Otherwise the difference is settled (counted) when the destination
/// had applied everything the source wrote up to after the source read, and a second source
/// read shows nothing changed in the range meanwhile, so no write in flight explains it.
async fn compare(
    ctx: &Ctx<'_>,
    m: &TenantMove,
    pending: &mut Pending,
    source: Chunk,
) -> Result<bool, StepError> {
    let lsn = ctx.deps.verifier.current_lsn(&m.from).await?;
    let rm = ReplicatedMove::of(m);
    let applied = ctx.deps.replicator.applied_through(&rm, lsn).await?;
    let (table, range) = (pending.table.as_str(), &pending.range);
    let copied = chunk(ctx, m, table, range, None, false).await?;
    if same(&source, &copied) {
        return Ok(true);
    }
    if applied && same(&source, &chunk(ctx, m, table, range, None, true).await?) {
        pending.settled += 1;
    }
    Ok(false)
}

/// The tenant's chunk of `table` on the source (`from`) or the destination.
async fn chunk(
    ctx: &Ctx<'_>,
    m: &TenantMove,
    table: &str,
    range: &KeyRange,
    limit: Option<u32>,
    from: bool,
) -> Result<Chunk, StepError> {
    let shard = if from { &m.from } else { &m.to };
    let verifier = &ctx.deps.verifier;
    Ok(verifier.chunk(shard, m.tenant, table, range, limit).await?)
}

pub(super) fn same(a: &Chunk, b: &Chunk) -> bool {
    a.rows == b.rows && a.digest == b.digest
}

/// The replicated events up to `verified_seq` are all `moved_in` (L8); an abort otherwise.
async fn moved_in_below(
    ctx: &Ctx<'_>,
    m: &TenantMove,
    pass: &Pass1,
) -> Result<Option<Outcome>, StepError> {
    let Some(seq) = pass.verified_seq else {
        return Ok(None);
    };
    let verifier = &ctx.deps.verifier;
    let missing = verifier
        .not_moved_in(&m.to, m.tenant, None, Some(seq))
        .await?;
    Ok((missing > 0).then(|| {
        Outcome::abort(format!(
            "verification pass 1: {missing} replicated events up to seq {seq} are not moved_in"
        ))
    }))
}

/// Compares the unresolved chunks again when the recheck interval has passed since the last
/// time.
async fn retry_due(ctx: &Ctx<'_>, m: &TenantMove, pass: &mut Pass1) -> Result<Step, StepError> {
    let now = ctx.now().unix_timestamp();
    let recheck = i64::try_from(ctx.settings.online.recheck.as_secs()).unwrap_or(i64::MAX);
    let due = pass.retried_at.is_none_or(|at| now - at >= recheck);
    if pass.unresolved.is_empty() || !due {
        return Ok(None);
    }
    let mut left = Vec::new();
    for mut pending in std::mem::take(&mut pass.unresolved) {
        ctx.hold(m).await?;
        match retry(ctx, m, &mut pending).await {
            Ok(true) => {}
            Ok(false) => left.push(pending),
            Err(StepError::Failed(err)) if !err.is(ErrorCode::ShardUnavailable) => {
                return Ok(Some(Some(unreadable(&pending.table, &err))));
            }
            Err(err) => return Err(err),
        }
    }
    pass.unresolved = left;
    pass.retried_at = Some(now);
    let failed: Vec<&str> = pass
        .unresolved
        .iter()
        .filter(|p| p.settled >= SETTLED_LIMIT)
        .map(|p| p.table.as_str())
        .collect();
    if failed.is_empty() {
        return Ok(Some(None));
    }
    Ok(Some(Some(Outcome::abort(format!(
        "verification pass 1: {} differ on the destination after {SETTLED_LIMIT} comparisons \
         with the replication caught up",
        failed.join(", ")
    )))))
}

/// Compares `pending` again; `true` once it matches.
async fn retry(ctx: &Ctx<'_>, m: &TenantMove, pending: &mut Pending) -> Result<bool, StepError> {
    let source = chunk(ctx, m, &pending.table, &pending.range, None, true).await?;
    compare(ctx, m, pending, source).await
}

/// Compares `pending` under the fence, where neither shard changes: `true` when it matches.
pub(super) async fn matches_under_fence(
    ctx: &Ctx<'_>,
    m: &TenantMove,
    pending: &Pending,
) -> Result<bool, StepError> {
    let source = chunk(ctx, m, &pending.table, &pending.range, None, true).await?;
    let copied = chunk(ctx, m, &pending.table, &pending.range, None, false).await?;
    Ok(same(&source, &copied))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_progress_round_trips() {
        let pass = Pass1 {
            started: true,
            table: Some("nodes".into()),
            after: Some(json!({"key": "3"})),
            audit_seq: Some(4),
            verified_seq: Some(9),
            chunks: 12,
            unresolved: vec![Pending {
                table: "groups".into(),
                range: KeyRange {
                    after: None,
                    through: Some(json!({"key": "a"})),
                },
                settled: 2,
            }],
            retried_at: Some(100),
        };
        assert_eq!(Pass1::of(&pass.to_value()), pass);
        assert_eq!(Pass1::of(&Value::Null), Pass1::default());
        assert!(!pass.walked());
    }
}
