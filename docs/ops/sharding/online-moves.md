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
> what they describe; the settings, secrets and schema below are in place, the online steps
> are not yet (a move runs fenced).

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
  `move.online.max_fence_seconds` is lifted and retried later.
- `post_verifying`: a full checksum of the destination as of cut-over against the departed
  source (pass 3, see [Verification](#verification)).

Each shard records its part in a move in `move_replication`; while a row exists there,
`rustdrive migrate` refuses to change that shard's schema and the departed purge leaves the
tenant's rows alone.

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
`copy_identity`: 56 tables) and `move_markers`. Not published: `relationship_outbox` and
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
      disable_on_error = true, synchronous_commit = off, enabled = false);
```

`failover = true` is added where the sources' standbys synchronize slots (PostgreSQL 17 or
later). The subscription is created disabled (its main slot exists at once) and enabled only
after the source has recorded its OID, then, in one transaction, the destination; so no
table-sync slot can exist that the source's teardown could not name. `start` is idempotent: a
resumed `preparing` finds the records, the publication and the subscription the first run made,
enables the subscription if the destination has not recorded its OID yet, and otherwise leaves
it as it is (one disabled since, by `disable_on_error` or the mover, stays disabled). The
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
| Lag in seconds | the walsender's `flush_lag` (`pg_stat_replication`, source; needs `pg_read_all_stats` for the mover's role, otherwise unreported) | `rustdrive_tenant_move_replication_lag_seconds{shard}` |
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
back by verification pass 2; `disable` and `enable` stop and resume the apply.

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
| `rustdrive_replication grants` | source | `SELECT` on all 57 published tables (`SELECT rustdrive_grant_replication();`) |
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

## Runbooks

Filled by W2-SAFETY: lag above the fence threshold, retained WAL near the limit, orphaned
replication objects, a mismatch found after cut-over, aborting online moves before an upgrade
(`rustdrive migrate --abort-online-moves`).
