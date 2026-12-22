# Online tenant moves

An online move copies a tenant to another shard with PostgreSQL logical replication while the
tenant keeps reading and writing on its source, then fences its writes for a few seconds
(5 s at most, `move.online.max_fence_seconds`; p99 target under 2 s) to catch up, verify and
cut over. It keeps every guarantee of the [fenced move](moves.md): one move per tenant, event
numbers, the audit chain, cursors and webhook positions unchanged, verification before
cut-over, abort before cut-over returning the tenant to its source. Where the shards lack a
prerequisite, `--mode auto` falls back to the fenced move.

Design and decisions L1–L22: [phase-9 design](../../../openspec/changes/phase-9-online-tenant-move/design.md)
and [streams](../../../openspec/changes/phase-9-online-tenant-move/streams.md).

> Status: phase 9 is being built. This guide's sections are filled by the streams that build
> what they describe.

## How it works

```text
planned → preparing → syncing → catching_up → quiescing → fencing → draining → final_sync
       → verifying → cutting_over → post_verifying → cleanup_pending → done
```

- `preparing`: the source publishes the tenant's rows of every copied table of the move
  manifest (filtered to the tenant, inserts, updates and deletes only, never `TRUNCATE`); the
  destination, `importing` behind its residency gate, subscribes.
- `syncing`, `catching_up`: PostgreSQL copies each table, then streams changes; verification
  pass 1 compares chunk checksums before the fence.
- `quiescing`: the tenant's job claims pause until none runs; writes continue.
- `fencing` to `cutting_over`: the short fence. A fence that would outlast
  `move.online.max_fence_seconds` is lifted and retried later. A mover that dies under the
  fence leaves it in place until its lease (60 s) expires; the next node counts the fence
  from the attempt's start, recorded before the fence is taken, and lifts it once the budget
  is spent (see [moves](moves.md#modes)).
- `post_verifying`: a full checksum of the destination as of cut-over against the departed
  source (pass 3, see [Verification](#verification)).

Each shard records its part in a move in `move_replication`; while a row exists there,
`rustdrive migrate` refuses to change that shard's schema and the departed purge leaves the
tenant's rows alone (see [Safety](#safety)).

## Safety

**Schema changes (L9).** Logical replication does not replicate DDL, so `rustdrive migrate`
(and `serve --migrate-on-start`) migrates each shard under its schema lock (session advisory
lock `0x5244_0006`, exclusive, held for the run) and refuses a shard that has migrations
pending while it records an online move:

```text
shard s1: failed: the shard takes part in online moves (move 0193… (tenant 0193…,
destination)); let them finish, or run `rustdrive migrate --abort-online-moves` to abort them
first
```

The other shards are migrated, and the command exits 1. A shard whose schema is current is not
refused, so nodes keep starting with `--migrate-on-start` during a move. `preparing` records a
move under the same lock, shared, so a move waits for a running migration, and a migration
waits for a move recording itself and then refuses. `--abort-online-moves` aborts every move a
shard records first (see [Aborting online moves before an upgrade](#aborting-online-moves-before-an-upgrade)).

**Departed purge (L11).** `tenants.departed_purge` neither lists nor purges a tenant the shard
records in a move, on either side: on a source its publication would replicate the deletes, on
a destination the subscription could write rows again. The move's teardown deletes the record;
the purge runs at its next tick.

**Job claims (L16).** `quiescing` pauses the tenant's job claims on the source
(`tenant_residency.claims_paused_at`): a queued job is not claimed there, and runs where the
tenant is next active with claims allowed: on the destination after cut-over (once: the
source is `departed` and never claims it), or on the source after an unfence or an abort. A
running job whose lease expired is still reclaimed, so `quiescing` does not wait forever for a
dead worker's job.

**Background writers under the fence.** The drain waits until the audit writer has chained
every audited event, the webhook dispatcher has passed the last event and the relationship
outbox is empty; under the fence the tenant writes nothing new, so these stay done. The audit
writer's checkpoints are the exception: they fall due by time, so the drain could not wait for
them. The writer therefore signs only `active` tenants' heads, and the shard refuses a
checkpoint of a `fenced` tenant (`tenant_moving`): once drained, a fenced tenant gets no row
from any background writer, so the final marker covers every row the destination must hold.
The head is signed where the tenant is `active` next (the destination after cut-over), well
within the audit verification's age bound.

**Replication janitor (L11).** `moves.replication_janitor` runs every 10 minutes on each
shard of an installation with more than one shard, on the shard's singleton lock (it counts in
`lock_connections`). It lists the shard's `rd_move_%` publications, subscriptions and slots,
the table-sync slots of recorded subscriptions and the `move_replication` records, and tears
down this shard's side of every move that no longer runs: finished (`cleanup_pending` and
later), aborted, or unknown to the catalog for over an hour (counted from the shard's record,
or from when the janitor first saw an unrecorded object; a catalog restored from a backup older
than the move does not know it). It keeps a running online move's objects, drops nothing while
the catalog cannot be read, and never drops a table-sync slot no record explains (it logs a
warning). `rustdrive_tenant_move_orphaned_objects{shard,kind}` (`publication`, `subscription`,
`slot`) counts what its last tick found without a running move.

## Prerequisites

Every shard that may be a source or destination of an online move needs:

| Item | Where | Why |
| --- | --- | --- |
| PostgreSQL 16 or later (17 pinned in compose and kind) | both shards | `pg_create_subscription`, `origin = none`, binary initial copy |
| `wal_level = logical` (a restart) | source | logical decoding |
| `max_replication_slots`, `max_wal_senders` for one slot plus `max_sync_workers_per_subscription` | source | the move's main and table-sync slots |
| `max_slot_wal_keep_size` set and positive (not `-1`, not `0`), at least twice the peak WAL rate × the longest expected sync (32 GB floor on the reference cluster) | source | a stalled destination must never fill the source's disk; the move aborts at `move.online.max_retained_wal_fraction` of it |
| `idle_replication_slot_timeout = 1d` (PostgreSQL 18) | source | last backstop for a forgotten slot |
| `max_logical_replication_workers`, `max_worker_processes` free | destination | the subscription's apply and table-sync workers |
| Role `rustdrive_replication` (`LOGIN REPLICATION`, nothing else) | source | the subscription's connection |
| `SELECT` for it on the published tables | source | migration 1204 grants it when the role exists; after creating the role later, run `SELECT rustdrive_grant_replication();` as the schema owner |
| `hostssl <db> rustdrive_replication <peer shard CIDR> scram-sha-256` in `pg_hba.conf`, port 5432 open between shard servers | source | the destination server connects to the source server |
| The CA of the source's certificate on the destination server | destination | `sslmode=verify-full` |

When an item is missing, `--mode online` refuses and names it with its shard and what was found
(`rustdrive admin shard check-replication <from> <to>` lists the same), and `--mode auto` runs a
fenced move instead. `.github/workflows/online-move.yml` checks both with a source at
`wal_level = replica` and every other item met (task 9.4), and, after an online move between
shards holding other tenants, that neither shard holds a row of a tenant placed elsewhere and
that the move's publication was exactly the manifest's tables with the tenant's row filter
(task 9.1).

Secrets, as files on the worker nodes that run the mover only (never API nodes):

| Setting | Holds |
| --- | --- |
| `database.shards.<id>.replication_url_file` | How other shards reach shard `<id>` as a publisher: `postgres://rustdrive_replication:…@<host>/<db>?sslmode=verify-full` |
| `database.shards.<id>.move_admin_url_file` | The schema-owner connection that creates and drops `<id>`'s publications and subscriptions; defaults to the shard's `url` |

A `replication_url` without exactly one `sslmode`, `verify-full` (a repeated or percent-encoded
`sslmode` key counts), stops startup unless `move.online.allow_insecure_transport = true`, which
kind and CI set and production must not. Every build honours that flag, with a warning at
startup per shard.
The connection string is stored in the destination's `pg_subscription` (readable by superusers
only) for the move's duration; it is never logged and never written to the catalog. Every
`move.online.*` setting is listed in [operations](../../operations.md#settings).

## Replication

The mover drives replication through `PgTenantReplicator`
(`crates/adapters/postgres/src/moves/logical/`), over each shard's `move_admin_url`. Every
object of a move is named `rd_move_<move id, 32 hex>`: the publication on the source, the
subscription on the destination and the subscription's slot on the source. Table-sync slots are
named by PostgreSQL, `pg_<subscription oid>_sync_<relid>_<system id>`; each shard records the
subscription's OID in its `move_replication` row, so the source can find and drop them.

**Publication** (source). Generated from the move manifest, never written by hand:

```sql
CREATE PUBLICATION rd_move_<id> FOR TABLE
  ONLY public.tenants WHERE (id = '<tenant>'),
  ONLY public.tenant_keks WHERE (tenant_id = '<tenant>'),
  …                                     -- every copied table of the manifest
  ONLY public.move_markers WHERE (tenant_id = '<tenant>')
WITH (publish = 'insert, update, delete');
```

Published: the tables the manifest copies verbatim (`copy`, `copy_events`, `copy_audit`,
`copy_identity`: 65 tables) and `move_markers`. Not published: `relationship_outbox` and
`audit_pending` (drained under the fence), `blob_orphan_sightings` (shard-local) and every
table without a tenant (`none`). `truncate` is never published: row filters do not apply to it,
so a replicated `TRUNCATE` would empty the table for every tenant of the destination.

Before anything subscribes, the mover reads the publication back from `pg_publication`,
`pg_publication_rel` and `pg_publication_namespace` and refuses the move (409) naming each
difference: a missing or extra table, another row filter, a column list, `truncate` or another
operation published, `FOR ALL TABLES` or a published schema. It also refuses when the
destination already holds a row of the tenant in any published table.

**Subscription** (destination), created only after that check:

```sql
CREATE SUBSCRIPTION rd_move_<id> CONNECTION '<source replication_url>' PUBLICATION rd_move_<id>
WITH (copy_data = true, binary = true, streaming = parallel, origin = none,
      disable_on_error = true, synchronous_commit = local, enabled = false);
```

`synchronous_commit = local` makes each table-sync state change durable on the destination
before its slot on the source is created or dropped, so a destination crash cannot leave a
table waiting for a slot that is gone (one local WAL flush per applied transaction; the source
never waits). `failover = true` is added where the sources' standbys synchronize slots (PostgreSQL 17 or
later). The subscription is created disabled (its main slot exists at once) and enabled only
after the source has recorded its OID, then, in one transaction, the destination; so no
table-sync slot can exist that the source's teardown could not name. `start` is idempotent: a
resumed `preparing` finds the records, the publication and the subscription the first run made,
enables the subscription if the destination has not recorded its OID yet, and otherwise leaves
it as it is (one disabled since, by `disable_on_error` or the mover, stays disabled; `syncing`
restarts a sync a worker error stopped, see below). The
records go into `move_replication` on both shards under
the shared schema lock, so a running `rustdrive migrate` makes them wait. The connection string
is passed as a literal on a connection without statement logging; errors name the step and the
SQLSTATE, never the statement or the server's message.

**Progress**, read on every poll and exported as metrics (labelled with the source shard, never
the tenant):

| Reported | Read from | Metric |
| --- | --- | --- |
| Each published table's sync state (`init`, `data`, `finished`, `sync`, `ready`) | `pg_subscription_rel` (destination) | `rustdrive_tenant_move_sync_tables{state}` |
| Subscription enabled | `pg_subscription.subenabled` (destination) | — |
| Lag in bytes: source WAL the subscription has not confirmed | `pg_current_wal_lsn() - confirmed_flush_lsn` of the main slot (source) | `rustdrive_tenant_move_replication_lag_bytes{shard}` |
| Lag in seconds | the walsender's `flush_lag` (`pg_stat_replication`, source; needs `pg_read_all_stats` for the mover's role; unreported when idle and caught up or without that role, which the mover's limits and the gauge count as 0 s) | `rustdrive_tenant_move_replication_lag_seconds{shard}` |
| Retained WAL of the main and table-sync slots, and the limit | oldest `restart_lsn`; `max_slot_wal_keep_size` (source) | `rustdrive_tenant_move_retained_wal_bytes{shard}` |
| A slot invalidated (`wal_status = lost`), or the main slot gone | `pg_replication_slots` (source) | — (the move aborts) |
| Apply errors, sync errors, conflicts (PostgreSQL 18) | `pg_stat_subscription_stats` (destination) | `rustdrive_tenant_move_apply_errors_total{shard,kind}` |

The gauges cover running moves only: per source shard, the lag and retained-WAL gauges show the
largest value among its running moves; the sync-table gauge counts the tables of every running
move. The teardown of either side of a move resets them (0 once no move of the shard runs) on
the worker that reported the move; a worker that loses a move to another one without tearing
it down keeps its last values until it restarts.

**Final position** (L8). `emit_marker` inserts the move's `move_markers` row and calls
`pg_logical_emit_message(true, 'rustdrive.move', '<move id>')` in one source transaction and
returns the message's position; the row is what makes the transaction reach the subscription.
`applied_through` compares that position with the destination's replication origin progress
(`pg_replication_origin_progress('pg_<oid>', true)`, flushed applies only): once it is reached,
every earlier change of the tenant is on the destination. A disabled subscription never reaches
it. `start_tracking` turns on the destination's applied-key log (`move_applied_keys`), read
back by verification pass 2; `disable` and `enable` stop and resume the apply. While the
subscription is disabled, `enable` waits up to 3 s for its workers to stop and leaves the slots
of the tables still being copied alone (a worker notices the disable only after its copy). It
then terminates the walsenders still holding the table-sync slots of the other unfinished
tables, and drops the idle slots of the tables still in
`init` or `data`: a worker whose table is in `init` fails when its slot already exists (what a
crash of the destination server mid-sync can leave), and either way such a table is copied
again from a new slot. Slots are named exactly, `pg_<suboid>_sync_<relid>_<sysid>` with the
destination's system identifier, so another move's slots from the same source are never
touched. `syncing` uses it to restart a table sync that a worker error stopped
(`disable_on_error`), at most 5 counted times per move; a restart while a stopped worker's
walsender still holds its slot (a destination lost without a TCP reset, until
`wal_sender_timeout`) is not counted. `syncing` never aborts on the sync error count, which
PostgreSQL updates after the disable; the count when every table is `ready`
(`tenant_moves.replication.excused_sync_errors`) does not fail later steps, and errors beyond it
do. `progress` reports each table's table-sync slot (absent, idle or held): a copied table
(`finishedcopy`) whose slot stays gone for 3 rechecks and at least 30 s can never resume, and the move aborts
naming it (a destination crash between the worker's slot drop and its local commit leaves
this).

**Teardown**, per side, idempotent, working with the other shard down:

- destination: `ALTER SUBSCRIPTION … DISABLE`, `SET (slot_name = NONE)`, `DROP SUBSCRIPTION`
  (detached, it needs no connection to the source), then the move's applied keys, markers and
  `move_replication` row;
- source: terminate the walsenders holding the move's slots, drop the main slot and every
  table-sync slot of the recorded subscription (retried while a subscriber takes them back; 503
  if it keeps doing so; any other failure, such as a missing privilege, is an error naming the
  step and its SQLSTATE), `DROP PUBLICATION`, then the markers (after the publication, so their
  deletion does not replicate) and the `move_replication` row.

A shard that cannot be reached (no connection, a connection exception, or a server shutting
down or recovering: SQLSTATE class 08, 57P01–57P03) answers 503 `shard_unavailable`; teardown
is retried until each
side is done. `list_objects` lists a shard's `rd_move_%` publications, subscriptions and slots,
its table-sync slots (tied to a move through the recorded OID) and its records: the replication
janitor's work list.

**Privileges of `move_admin_url`.** On a source: owner of the published tables (to create the
publication), `REPLICATION` (to drop slots) and the right to terminate the replication role's
walsenders (`pg_signal_backend`). On a destination: `pg_create_subscription`, `CREATE` on the
database and `EXECUTE` on `pg_replication_origin_progress(text, boolean)` (granted to superusers
only by default). The schema owner `rustdrive migrate` uses is a natural choice; a superuser
works too.

**Prerequisites probe.** `TenantReplicator::probe` checks, without changing anything:

| Item | Shard | Passes when |
| --- | --- | --- |
| `server_version` | both | PostgreSQL 16 or later |
| `wal_level` | source | `logical` |
| `max_replication_slots`, `max_wal_senders` | source | at least 1 + the destination's `max_sync_workers_per_subscription` free |
| `max_slot_wal_keep_size` | source | greater than 0 (`-1`, unbounded, and `0`, which keeps no WAL, are refused) |
| `rustdrive_replication role` | source | exists with `LOGIN REPLICATION`, not a superuser |
| `rustdrive_replication grants` | source | `SELECT` on all 66 published tables (`SELECT rustdrive_grant_replication();`) |
| `replication_url` | source | `database.shards.<id>.replication_url` configured |
| `sslmode` | source | exactly one `sslmode`, `verify-full` (or `move.online.allow_insecure_transport`) |
| `max_logical_replication_workers` | destination | at least 1 + `max_sync_workers_per_subscription` free |
| `create subscription` | destination | the three destination privileges above |

Each finding carries what was found (a setting or a count, never a connection string); a
shard that cannot be reached is 503, never a pass. `rustdrive admin shard check-replication
<from> <to>` prints this report (its command is added with the online steps, W2-ONLINE).
Reachability between the servers is proven only by creating the subscription; a connection
failure there is reported as an error of the `create the subscription` step (what the move then
does is the online steps' policy). The source's own `move_admin_url` privileges (`REPLICATION`,
`pg_signal_backend`) are not probed: check them with the list above, or a teardown fails with
42501 naming its step.

## Verification

`--verify` picks how a move is verified (decision L15). `full`, the default when the phase-8
estimate of the checksum fits under a second, runs the fenced move's checksum of every table
under the fence. `incremental` splits the work into three passes so the fence only checks what
changed:

| Pass | When | Compares | On a difference |
| --- | --- | --- | --- |
| 1 | `catching_up`, before the fence | every replicated table in chunks of `move.online.verify_chunk_rows` rows (key order, count and digest as `rustdrive_move_checksum`) | compared again on the next poll; aborts when a chunk still differs after 3 comparisons made with the destination caught up and the source chunk unchanged |
| 2 | `verifying`, under the fence | row counts; every row the apply wrote since pass 1 (`move_applied_keys`) against the source; the audit heads, and the tail after pass 1's head row by row; events not `moved_in` above `verified_seq` (or above the lowest event applied since pass 1 started, when lower); pass-1 chunks still unresolved | aborts naming the tables |
| 3 | `post_verifying`, after cut-over | every table: the destination's snapshot exported at cut-over against the departed source | records `mismatch`, holds the source rows (see below) |

The verification report (`move-status`) carries `pass2` (rows and chunks compared again) and
`post_verify` (`result`: `matched`, `mismatch`, `incomplete` or `skipped`; `tables`; `reason`;
`source_held`). Pass 1's progress is recorded every 16 chunks, so another node resumes the walk
where it stopped.

- **Waiting.** While a chunk differs with the replication caught up, the move does not fence; it
  rechecks every 5 seconds. A tenant that stops writing never advances the
  subscription's position, so its chunks never count as caught up: the exact comparison under
  the fence decides them.
- **Snapshot.** The worker that cuts over exports the destination's snapshot and holds it in an
  open transaction for at most `move.online.post_verify_timeout_seconds`. Pass 3 must run in
  that process: if the worker stops, pass 3 records `incomplete` (nothing is held), as it does
  when the time runs out. Exporting holds back the destination's vacuum for that long.
- **Mismatch.** The source rows stay: the departed purge skips the tenant, the move stays at
  `cleanup_pending` past the retention, and a new move of the tenant is refused (409 naming
  `move-release-source`). `rustdrive_tenant_move_post_verify_total{result="mismatch"}` counts it
  and the worker logs an error naming the tables. Compare the named tables on both shards,
  repair the destination (the tenant has been writing there since cut-over), then run
  `rustdrive admin tenant move-release-source --org <org>`; the move finishes and the purge
  deletes the source rows after the retention.

## Dashboard and alerts

The Grafana dashboard `Rustdrive / Online moves` (`deploy/dashboards/online-moves.json`) shows
the moves by step, the tables by sync state, the lag, retained WAL and apply errors per source
shard, the orphaned replication objects, the online fence durations against the 2 s target and
the fence attempts, the online step durations and how pass 3 ended. The alerts of
`deploy/alerts/rules.yaml` (L18) lead to the runbooks below:

| Alert | Runbook |
| --- | --- |
| `RustdriveTenantMoveReplicationLagHigh` (30 min above the fence's lag limits) | [Lag above the fence threshold](#lag-above-the-fence-threshold) |
| `RustdriveTenantMoveRetainedWalHigh` (80 % of the mover's WAL limit) | [Retained WAL near the limit](#retained-wal-near-the-limit) |
| `RustdriveTenantMoveOrphanedReplication` (an orphan for an hour) | [Orphaned replication objects](#orphaned-replication-objects) |
| `RustdriveTenantOnlineFenceSlow` (an online fence over 2 s) | [Lag above the fence threshold](#lag-above-the-fence-threshold): a fence waits for the lag it starts with |
| `RustdriveTenantMovePostVerifyMismatch` | [Mismatch after cut-over](#mismatch-after-cut-over-pass-3) |

The lag thresholds of the rules follow `move.online.fence_max_lag_bytes` and
`fence_max_lag_ms`, and the retained-WAL one 0.8 x `max_retained_wal_fraction` x a 32 GiB
`max_slot_wal_keep_size`: change them with those settings ([dashboards and
alerts](../../../deploy/dashboards/README.md#alerts)).

## Runbooks

### Prerequisites checklist

Before the first online move between two shards, and after changing either server:

1. `rustdrive admin shard check-replication <from> <to>` exits 0. Fix each item it names as the
   [prerequisites](#prerequisites) table says; `wal_level` and the slot and worker limits need
   a restart of that server.
2. Its line `<from> writes N bytes of WAL per second`, times the longest sync you expect (the
   tenant's rows / 20,000 per second, the estimate's copy rate), stays well under
   `move.online.max_retained_wal_fraction` (half by default) of the source's
   `max_slot_wal_keep_size`; `move` refuses a move over it unless `--force`. Otherwise raise
   the limit, or move at a quieter time.
3. The source's disk has room for `max_slot_wal_keep_size` of WAL on top of its usual peak.
4. On PostgreSQL 18, `idle_replication_slot_timeout = 1d` on the source.
5. Each worker running the mover has `database.shards.<id>.replication_url_file` (and, where
   the shard's `url` cannot create publications and subscriptions, `move_admin_url_file`), and
   `move.online.allow_insecure_transport` is unset in production.
6. `rustdrive migrate` reports every shard current: a migration pending on a shard taking part
   in a move is refused until the move ends.

### Lag above the fence threshold

An online move fences only once the destination trails the source by at most
`move.online.fence_max_lag_bytes` and `move.online.fence_max_lag_ms` for
`move.online.fence_stable_samples` samples in a row; until then it stays in `catching_up`.

1. `rustdrive admin tenant move-status --org <org>`: the step and the fence attempts.
2. `rustdrive_tenant_move_replication_lag_bytes{shard}` and `_seconds`: a growing lag means the
   destination applies slower than the source writes; a flat, high one usually a busy
   destination or an apply that stopped.
3. `rustdrive_tenant_move_apply_errors_total{shard,kind}` rising: the subscription hit an error
   and disabled itself (`disable_on_error`). An apply error or a conflict aborts the move. A
   table-sync worker's error while the move syncs (`kind="sync"`, for example a stale
   table-sync slot after the destination server crashed) is retried: the mover drops the
   table-sync slots of the unfinished tables on the source and enables the subscription again,
   up to 5 times per move, then aborts. The destination server's log names the cause.
4. If the source simply writes faster than the destination applies, wait for a quieter period
   (the move keeps syncing until `move.online.max_sync_hours`), or abort it (`move-abort`) and
   move the tenant fenced (`--mode fenced`) in a maintenance window.

Raising `fence_max_lag_bytes` or `fence_max_lag_ms` lengthens the fence by the time it takes to
apply that much lag.

### Retained WAL near the limit

`rustdrive_tenant_move_retained_wal_bytes{shard}` is the WAL the move's slots keep on the
source. The move aborts by itself once it reaches `move.online.max_retained_wal_fraction` of
`max_slot_wal_keep_size`, before PostgreSQL gives the WAL up (`wal_status = lost`, which also
aborts the move).

1. Check that the destination keeps up (see the lag runbook): a stalled or unreachable
   destination is the usual cause.
2. If the source's disk is at risk now, abort the move: `rustdrive admin tenant move-abort
   --org <org>`. The abort drops the source's slots as soon as the source is reachable, even
   with the destination down, so the WAL is released at once.
3. If the WAL rate is the cause, raise `max_slot_wal_keep_size` (a reload), and the disk with
   it, before trying again.

### Orphaned replication objects

`rustdrive_tenant_move_orphaned_objects{shard,kind}` above 0 means the shard holds replication
objects of a move that no longer runs. The janitor drops them at its next tick (within 10
minutes), or an hour after the shard recorded a move the catalog does not know, so a value
that stays up for over an hour means it cannot:

1. The worker log: the `moves.replication_janitor` tick errors name the failing step and its
   SQLSTATE (42501 is a missing privilege of `move_admin_url`); a warning names table-sync
   slots no record explains.
2. What is there, on the shard:

   ```sql
   SELECT pubname FROM pg_publication WHERE pubname LIKE 'rd\_move\_%';
   SELECT subname FROM pg_subscription WHERE subname LIKE 'rd\_move\_%';
   SELECT slot_name, active, wal_status FROM pg_replication_slots
    WHERE slot_name LIKE 'rd\_move\_%' OR slot_name LIKE 'pg\_%\_sync\_%';
   SELECT * FROM move_replication;
   ```

3. A table-sync slot no record explains (`pg_<oid>_sync_…` whose `<oid>` is no
   `move_replication.subscription_oid`) is dropped by hand once no subscription uses it:
   `SELECT pg_drop_replication_slot('<name>');` (terminate its walsender first if `active`).
4. Never drop the objects of a running move: `move-abort` it instead.

### Mismatch after cut-over (pass 3)

Verification pass 3 (`post_verifying`, L15) compares every table of the destination as of
cut-over with the departed source. A mismatch cannot undo the cut-over: the move records the
differing tables in its verification report, alerts, and keeps the source's rows past
`move.source_retention_hours` until an operator clears it. (Pass 3 lands with W2-VERIFY; until
then `post_verifying` only drops the source's replication.)

1. `rustdrive admin tenant move-status --org <org>`: the differing tables, with their counts
   and checksums on both shards.
2. Compare the tenant's rows of each table on both shards: the source still holds them, as
   `departed`, and nothing writes them there.
3. Repair the destination from the source. The destination serves the tenant now: write the
   fix through the application where you can, so the audit chain records it; then run
   `rustdrive admin audit verify` for the tenant.
4. Clear the hold, so the departed purge deletes the source's rows.

Report the mismatch: with DDL locked out, no `TRUNCATE` published and apply errors aborting the
move, it points at a bug.

### Aborting online moves before an upgrade

A release with migrations cannot migrate a shard that takes part in an online move. Before an
upgrade, either let the running moves finish (`move-status` reaches `cleanup_pending`), or
abort them as part of the migration:

```sh
rustdrive migrate --abort-online-moves
```

For every configured shard it aborts each move the shard records through the move state
machine (job claims resumed, the source `active` again, replication torn down on both shards,
the destination's import discarded and purged), waiting up to 10 minutes per move while
another node carries the abort out; the records of a finished move, or of one the catalog does
not know, are torn down directly. It prints `shard <id>: aborted online move <id>` for each,
then migrates as `rustdrive migrate` does. A move past `cutting_over` cannot abort: the command
names it, migrates nothing and exits 1; let that move finish (minutes) and run it again. Run
it with the schema-owner credentials of `rustdrive migrate` and the move settings of the
workers (`database.shards.<id>.move_admin_url_file`). Start the aborted moves again after the
upgrade.
