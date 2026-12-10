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
  pass 1 compares checksums before the fence.
- `quiescing`: the tenant's job claims pause until none runs; writes continue.
- `fencing` to `cutting_over`: the short fence. A fence that would outlast
  `move.online.max_fence_seconds` is lifted and retried later.
- `post_verifying`: a full checksum of the destination as of cut-over against the departed
  source.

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

Filled by W2-LOGICAL: the publication's definition and its check against the manifest, the
subscription's options, progress and lag, teardown, and
`rustdrive admin shard check-replication`.

## Runbooks

Filled by W2-SAFETY: lag above the fence threshold, retained WAL near the limit, orphaned
replication objects, a mismatch found after cut-over, aborting online moves before an upgrade
(`rustdrive migrate --abort-online-moves`).
