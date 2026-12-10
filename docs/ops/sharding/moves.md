# Moving a tenant

A tenant (one organization) moves from its shard to another with
`rustdrive admin tenant move`. The move is **fenced**: from the fence to the cut-over the
tenant's reads keep working and its writes answer 503 `tenant_moving` with `Retry-After: 5`.
Other tenants of both shards are not affected. Event numbers, the audit chain and its anchors,
change cursors, SSE `Last-Event-ID`s and webhook positions come through unchanged.
Design: decision T16 of the [phase-8 design](../../../openspec/changes/phase-8-tenant-sharding/design.md).

## Commands

```sh
rustdrive admin tenant move --org acme --to s1           # check, record and run the move
rustdrive admin tenant move --org acme --to s1 --force   # also when over the fence budget
rustdrive admin tenant move-status --org acme            # the current or last move
rustdrive admin tenant move-abort --org acme             # accepted until cutting_over
```

The commands read the same settings as the server (`database.*` and `move.*`). `move` checks
the move, records it in the catalog and runs it in the command's process until the cut-over
(exit 0) or an abort (exit 1, with the reason). If the command is interrupted, the move is left
in the catalog, and the next worker that runs the `tenants.mover` singleton resumes it once the
command's lease expires (60 s). `move-status` prints the step, start, fence time, error and
verification report:

```text
move 01a25d38-b3d9-72c5-8792-b4bcf9c90bb7 of acme: s0 -> s1
step: cleanup_pending
started: 2026-12-09 23:52:06.873777 +00:00:00 by cli:ops
fenced at: 2026-12-09 23:52:06.9551 +00:00:00 (until 2026-12-09 23:52:41.045157 +00:00:00 or later)
verification: {"audit_head":{"matches":true,...},"tables":{...}}
source rows kept until: 2026-12-10 23:52:41.04 +00:00:00
```

`move-abort` records the abort. If no other process holds the move, it carries the abort out
and exits 0. Otherwise it exits 1, and the process holding the move aborts it at its next step.

A move is refused before anything changes when:

- the destination is the tenant's own shard, or either shard is not `active` in the catalog;
- the shards' migration sets differ (migrate both first);
- the tenant has an unfinished move (one move per tenant at a time);
- the estimated fenced time (the tenant's rows at 20,000 rows/s, three passes: copy, checksum
  on each side) exceeds `move.max_fenced_seconds` and `--force` is not given.

## Steps

Each step is idempotent and runs under a lease on the move's catalog row. A process that dies
in any step leaves the move to another, which repeats the step. A process that loses its lease
(a stall longer than the lease) stops before its next write.

| Step | What happens | Tenant |
|---|---|---|
| `planned` | The checks above, again | served by the source |
| `preparing` | The destination records the tenant as `importing` at the next placement epoch | served by the source |
| `fencing` | The source takes the tenant's gate lock exclusively (waiting up to 10 s for in-flight transactions, three tries), marks the tenant `fenced`, and the catalog placement becomes `moving` | reads only |
| `draining` | Waits until the tenant has no running job, no audited event still to chain, no pending relationship write and, with an active webhook, no event still to dispatch; after `move.drain_timeout_seconds` from the fence, the move aborts | reads only |
| `copying` | Copies every tenant table to the destination in foreign-key order, and advances the destination's sequences (event numbers among them) past the source's | reads only |
| `verifying` | Compares row counts and checksums of every table, and the audit chain heads, on both sides; any difference aborts | reads only |
| `cutting_over` | The destination becomes `active` and appends `tenant.moved` (from, to, epoch) to the tenant's events, the catalog placement switches to the destination at the new epoch, and the source marks the tenant `departed` | served by the destination |
| `cleanup_pending` | The source rows stay, inert, for `move.source_retention_hours` | served by the destination |
| `done` | `tenants.departed_purge` deletes the source rows | served by the destination |

While fenced, a move that runs past `move.max_fenced_seconds` aborts at its next step, unless it
was started with `--force`.

`tenant.moved` is an audited event: the destination's audit writer chains it right after the
copied head, so `rustdrive admin audit verify` passes across the move and shows where it
happened.

## Aborts

Any failure before `cutting_over` aborts the move: a destination that becomes unreachable, a
drain or fence timeout, a verification difference, an operator's `move-abort`. The abort deletes
what the destination received (the tenant becomes `departed` there and its copied rows are
purged), unfences the source and puts the catalog placement back to `active` on the source at
its old epoch. Nothing the tenant wrote is lost, because nothing could be written during the
fence. Retry the move once the cause is fixed.

From `cutting_over` on, a move only goes forward: a failure in the cut-over is retried, as each
of its three writes is idempotent. `move-abort` then answers 409.

## Monitoring

| Metric | Meaning |
|---|---|
| `rustdrive_tenant_moves{state}` | Unfinished moves by step, set by the `tenants.mover` singleton |
| `rustdrive_tenant_move_step_seconds{step}` | Time each finished step took |
| `rustdrive_tenant_fenced_seconds` | Time from the fence to the cut-over (or the abort) |

Each step is logged (`tenant move step recorded`, with the move ID, tenant, shards and error),
and an abort is logged at `WARN` with its reason.

## In this build

The rows are copied by the `TenantMover` adapter of the copy stream (W2-MOVE-COPY). Until it
lands, a move fences, drains and then aborts at `copying` with 503 `unavailable`, which leaves
the tenant on its source. The worker registers the `tenants.mover` singleton with the per-shard
runtime (W2-RUNTIME); until then a move runs only in the `move` command's process.
