# Moving a tenant

A tenant (one organization) moves from its shard to another with
`rustdrive admin tenant move`, **online** or **fenced** ([Modes](#modes)). This page describes
the fenced move; the [online move](online-moves.md) streams the rows with logical replication
before a fence of a few seconds and shares its checks, cut-over, aborts and commands. In a
fenced move, from the fence to the cut-over the
tenant's reads keep working and the source shard refuses its writes (`tenant_moving`; see
[In this build](#in-this-build) for the HTTP answer). Other tenants of both shards are not
affected. Event numbers, the audit chain and its anchors,
change cursors, SSE `Last-Event-ID`s and webhook positions come through unchanged.
Design: decision T16 of the [phase-8 design](../../../openspec/changes/phase-8-tenant-sharding/design.md).

## Commands

```sh
rustdrive admin tenant move --org acme --to s1           # check, record and run the move (--mode auto)
rustdrive admin tenant move --org acme --to s1 --mode online --verify full
rustdrive admin tenant move --org acme --to s1 --mode fenced --force   # also when over the fence budget
rustdrive admin shard check-replication s0 s1            # an online move's prerequisites
rustdrive admin tenant move-status --org acme            # the current or last move
rustdrive admin tenant move-abort --org acme             # accepted until cutting_over
rustdrive admin tenant move-release-source --org acme    # after an online move held its source (online-moves.md)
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

`move-release-source` releases the source rows an online move keeps after its verification
after cut-over found tables that differ (see [online moves](online-moves.md#verification)); a
new move of the tenant is refused until then.

A move is refused before anything changes when:

- the destination is the tenant's own shard, or either shard is not `active` in the catalog;
- the shards' migration sets differ (migrate both first);
- the tenant has an unfinished move (one move per tenant at a time);
- the tenant left the destination less than `move.source_retention_hours` ago (its old rows,
  the audit chain among them, stay there until then; move it back after the retention);
- the estimated fenced time (the tenant's rows at 20,000 rows/s, three passes: copy, checksum
  on each side) exceeds `move.max_fenced_seconds` and `--force` is not given.

## Modes

`--mode` chooses how the rows get across (decision L13):

| Mode | What it does |
|---|---|
| `auto` (default) | Runs the prerequisites probe (`rustdrive admin shard check-replication <from> <to>`): online when every prerequisite holds, else fenced when the fenced estimate fits `move.max_fenced_seconds` (or `--force` is given), else refuses naming the missing prerequisites and the budget |
| `online` | Online, or refused (409) naming each missing prerequisite with its shard and what the probe found |
| `fenced` | The fenced move described here, whatever the probe says |

What each mode costs the tenant:

| | Fenced | Online |
|---|---|---|
| Writes refused (`tenant_moving`) | From the fence to the cut-over: the whole copy and its verification, at most `move.max_fenced_seconds` unless `--force` | Only for the final catch-up, verification and cut-over: at most `move.online.max_fence_seconds` per attempt (a few seconds) while the mover runs; up to the lease (60 s) plus `max_fence_seconds` when the mover dies under the fence (below) |
| Fence held back by | Nothing: the fence comes first | A subscriber more than `move.online.fence_max_lag_bytes` behind, or a job of the tenant still running (its claims paused); the tenant writes meanwhile |
| Fence not granted (each of its tries waits `move.online.fence_lock_timeout_ms` for the tenant's running transactions) or over budget | (does not apply) | The tenant is unfenced, the move goes back to `catching_up` and fences again; after `move.online.max_fence_attempts` it aborts with the tenant active on its source |
| Verification | Full checksum under the fence | `--verify full` or `incremental` (below) |
| Prerequisites | None beyond both shards being up | Those of `check-replication` ([online moves](online-moves.md#prerequisites)) |

In both modes a mover that dies mid-step leaves its lease to expire; another node claims the
move and repeats the step it was in, so a move finishes (or aborts) whichever node ran it. A
mover that dies under an online move's fence (from `fencing` to `verifying`) leaves the
tenant's writes refused until then: the bound on the fence is therefore the lease (60 s) plus
`move.online.max_fence_seconds`, plus the time another node's mover takes to claim the move,
not `max_fence_seconds` alone. The next node counts the fence from the attempt's start, which
`fencing` records before it takes the fence, so it finds the budget spent and unfences first;
the move then fences again as a new attempt. A change cursor, an SSE `Last-Event-ID` and a webhook subscription span either kind of move: every
change of the tenant, including those written during an online move's sync, appears once and
in commit order, and each webhook event is delivered once.

A probe that cannot reach a shard fails the command (503); it never falls back. An online move
checks the prerequisites again when it starts running, and aborts naming them if one went
missing meanwhile.

`--verify` chooses what an online move checks under its fence: `full` runs this page's
checksum of every table; `incremental` checks in three passes ([online
moves](online-moves.md#verification)): chunk checksums before the fence (pass 1), the row
counts and every row applied since pass 1 under the fence (pass 2), and, after cut-over, a
full checksum of the destination's snapshot exported at cut-over against the departed source
(pass 3, which holds the source rows on a mismatch). Without `--verify`, a tenant whose full
checksum takes under a second (fewer than about 6,600 rows) is verified in full, a larger one
incrementally. `--verify full` is refused
(409) when the fenced estimate of the tenant exceeds `move.online.max_fence_seconds`: the fence
never outlasts it, so such a check could never finish. A fenced move always verifies in full;
`--verify incremental` is refused with `--mode fenced`, and with `--mode auto` when the move
would fall back to fenced.

Under the fence every call (the drain check, the marker wait, the copies, the verification)
runs within what is left of `move.online.max_fence_seconds`; when it runs out the call is
cancelled and the tenant unfenced. Before the fence, a shard that cannot be reached makes the
move wait (released, checked again later) until `move.online.max_sync_hours`, then abort. An
abort tears the replication down on each shard as soon as that shard is reachable: the
source's publication and slots go even while the destination is down, and the destination is
purged once its subscription is gone.

`move` stops following an online move once an abort was requested: it prints where the move
stands and exits 1 (`move-status` follows it from there).

An online move also estimates the WAL its sync retains: the source's WAL rate (the probe
samples the WAL position over a second and takes the larger of that and the server's average
since its statistics were reset, `pg_stat_wal`) times the estimated sync time (the tenant's
rows at the estimate's copy rate, at least a second) must stay under
`move.online.max_retained_wal_fraction` of the source's `max_slot_wal_keep_size`. `move`
refuses (409) a move over it unless `--force`, naming `--mode fenced` as the alternative, and
`planned` checks it again when the move starts; `check-replication` prints the measured rate.
A rate the probe cannot measure (a source in recovery) is not refused. During the sync the
sampled retained WAL still aborts the move when it reaches that share.

At most `move.online.max_per_source_shard` online moves run out of a shard and
`move.online.max_per_destination_shard` into one (1 each by default; each subscription
decodes the source's whole WAL). A move over a limit waits in `planned`, released, and starts
when the older moves of those shards have dropped their replication; `move` follows it
meanwhile. Fenced moves keep one move per tenant as their only limit.

`move-status` shows the mode, the verification mode and, for an online move, how many times
it fenced the tenant:

```text
move 01a25d38-b3d9-72c5-8792-b4bcf9c90bb7 of acme: s0 -> s1
mode: online (verify incremental)
step: cleanup_pending
fence attempts: 1
```

## Steps

Each step is idempotent and runs under a lease on the move's catalog row. A process that dies
in any step leaves the move to another, which repeats the step. A process that loses its lease
(a stall longer than the lease) writes nothing more: each catalog placement write checks the
lease in the same transaction, and each shard residency write renews it while holding the
tenant's residency row, so a stalled process can never undo what a later process (or a later
move) wrote.

| Step | What happens | Tenant |
|---|---|---|
| `planned` | The checks above, again | served by the source |
| `preparing` | The destination records the tenant as `importing` at the next placement epoch | served by the source |
| `fencing` | The source takes the tenant's gate lock exclusively (waiting up to 10 s for in-flight transactions, three tries), marks the tenant `fenced`, and the catalog placement becomes `moving` | reads only |
| `draining` | Waits until the tenant has no running job, no audited event still to chain, no pending relationship write (with `authz.backend = "pyloros"`; with `postgres` nothing delivers them, so the copy carries them to the destination in commit order) and, with an active webhook, no event still to dispatch; after `move.drain_timeout_seconds` from the fence, the move aborts | reads only |
| `copying` | Copies every tenant table to the destination in foreign-key order, and advances the destination's sequences (event numbers among them) past the source's; checks the fence budget before each table | reads only |
| `verifying` | Compares row counts and checksums of every table, and the audit chain heads, on both sides; any difference aborts; checks the fence budget before each table | reads only |
| `cutting_over` | The destination becomes `active` and appends `tenant.moved` (from, to, epoch) to the tenant's events, the catalog placement switches to the destination at the new epoch, and the source marks the tenant `departed` | served by the destination |
| `cleanup_pending` | The source rows stay, inert, for `move.source_retention_hours` | served by the destination |
| `done` | `tenants.departed_purge` deletes the source rows | served by the destination |

While fenced, a move that runs past `move.max_fenced_seconds` aborts before its next table
(copy or checksum) or step, unless it was started with `--force`.

`tenant.moved` is an audited event: the destination's audit writer chains it right after the
copied head, so `rustdrive admin audit verify` passes across the move and shows where it
happened.

## Aborts

Any failure before `cutting_over` aborts the move: a destination that becomes unreachable, a
drain or fence timeout, a verification difference, an operator's `move-abort`. The abort first
unfences the source and puts the catalog placement back to `active` on the source at its old
epoch, so the tenant can write again, then deletes what the destination received (the tenant
becomes `departed` there and its copied rows are purged). Nothing the tenant wrote is lost,
because nothing could be written during the fence. Retry the move once the cause is fixed.

If the destination is still unreachable, the abort stops after giving the source back: the move
stays unfinished (`move-status` shows `abort requested`) and is retried every 30 s until the
destination answers. Until then the tenant cannot start another move.

From `cutting_over` on, a move only goes forward: a failure in the cut-over is retried, as each
of its three writes is idempotent. `move-abort` then answers 409.

A move whose step fails (a cut-over or an abort that cannot finish yet) is logged at `WARN`
(`tenant move step failed; retrying later`) and waits 30 s before any process claims it again.
The `tenants.mover` singleton goes on with the other moves meanwhile.

## Monitoring

| Metric | Meaning |
|---|---|
| `rustdrive_tenant_moves{state}` | Unfinished moves by step, set by the `tenants.mover` singleton |
| `rustdrive_tenant_move_step_seconds{step, mode}` | Time each finished step took |
| `rustdrive_tenant_fenced_seconds{mode}` | Time from the fence to the cut-over (or the abort; for an online move also to an unfence) |
| `rustdrive_tenant_move_fence_attempts_total{result}` | Online fences by how they ended: `cut_over`, `unfenced`, `aborted` (also the last fence-lock attempt, never granted, that aborts the move) |
| `rustdrive_tenant_move_post_verify_total{result}` | Online moves verified after cut-over: `matched`, `mismatch` (the source rows are held; alert on it), `incomplete` (snapshot gone or `move.online.post_verify_timeout_seconds` reached), `skipped` (verified in full under the fence) |

Each step is logged (`tenant move step recorded`, with the move ID, tenant, shards and error),
and an abort is logged at `WARN` with its reason.

## End-to-end test

`tests/sharding/move-cli.sh` runs the commands against a served installation of two shards
(`deploy/compose.shards.yaml`: a catalog server, two shard servers and RustFS; the sharding
workflow runs it): `migrate`, `catalog init` and `shard add s1` set it up; a tenant created
through the API on `s0` with files and a webhook moves to `s1` while `move-status` is followed
(its pending relationship outbox entries arrive in order), then downloads its files with their
SHA-256 from `s1` and gets a webhook delivery from there, each event once; a second tenant's
move, held in `draining` by events the stopped worker has not dispatched, refuses its upload and
its folder creation with 503 `tenant_moving` and `Retry-After`, is aborted with `move-abort`,
and the tenant is served by `s0` again, with no row left on `s1`.

```sh
docker compose -p rustdrive-shards -f deploy/compose.shards.yaml up -d --wait
cargo build -p rustdrive --bin rustdrive --example test_issuer
tests/sharding/move-cli.sh
docker compose -p rustdrive-shards -f deploy/compose.shards.yaml down -v
```

## In this build

Online moves replicate through `PgTenantReplicator`, over each shard's `move_admin_url` (its
`url` when unset), reaching a source through its `replication_url`. A shard without
`replication_url`, or failing any other prerequisite, fails the probe: `auto` moves its tenants
fenced, `online` is refused, and `check-replication` exits 1 naming what is missing.
Subscriptions are created without slot failover.

`quiescing` sets `tenant_residency.claims_paused_at` on the source; the PostgreSQL job claim
skips the jobs of a tenant whose claims are paused, so the drain under the fence waits only for
the jobs already running when the move reached `quiescing`.

The rows are copied by `PgTenantMover`, over each shard's `url` and its audit writer
credential (`database.shards.<id>.audit_url`, else `url`). On a node with more than one shard,
every worker runs the `tenants.mover` singleton on a lock in the catalog's database (one holder
for the installation, on a 2-connection lock pool of its own): every poll interval (5 s) its
holder claims a move whose lease has expired and runs it on, repeating the step it was in. A
move whose command or worker died therefore cuts over (or aborts) about one lease (60 s) later
on whichever worker holds the singleton. Each worker also runs `tenants.departed_purge` on the
lock of each shard it serves: hourly, it deletes the rows of tenants that left the shard more
than `move.source_retention_hours` ago (at least an hour), with no blob-store call.

A fenced tenant's write gets 503 `tenant_moving` with `Retry-After` (the shard refuses it with
SQLSTATE 25006 and the request gate answers it).
