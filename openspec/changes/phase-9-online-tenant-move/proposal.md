# Proposal

Phase 9 · Online tenant move ([ROADMAP.md](../../../ROADMAP.md)). About 2–3 weeks. It depends on phase 8 (`phase-8-tenant-sharding`): the move state machine, fence, drain, table manifest, checksums, sequence advance, cut-over, abort and departed purge of phase 8's fenced move are reused unchanged; phase 9 replaces only how the rows get to the destination and how long the fence lasts. The owner accepted this split in phase 8 (its streams.md open question 1).

## Why

Phase 8's fenced move keeps a tenant's writes refused (503 `tenant_moving`) for the whole drain, copy and verification. That is bounded by `move.max_fenced_seconds` (300 s by default), so a tenant whose copy takes longer needs `--force` and a maintenance window, and every move is a visible write outage for its users. Rebalancing large tenants, draining a shard for maintenance or retiring hardware therefore needs downtime. Phase 9 copies and then streams the tenant's rows with PostgreSQL logical replication while it keeps writing, so the fence shrinks to the last few seconds: stop writes, let the destination catch up to a known position, verify what changed, cut over.

## What Changes

- **Online move mode** (`rustdrive admin tenant move --mode online|fenced|auto`): before the fence, a per-move publication on the source (every tenant table of the phase-8 manifest with the row filter `tenant_id = X`, no `TRUNCATE`) and a subscription on the destination copy the tenant's rows and stream its changes while the tenant stays writable. The destination stays `importing`, so the residency gate refuses every request there until cut-over.
- **Short fence**: the mover fences only when replication lag is under a threshold, pauses job claims for the tenant beforehand so the drain has nothing long to wait for, and after the fence waits until the destination has applied a marker written on the source. If the fence would exceed `move.online.max_fence_seconds`, the source is unfenced and the attempt retried. The target is a write-unavailability p99 under 2 s on the reference cluster.
- **Verification without a long fence**: the phase-8 checksums run in full before the fence while replication streams, then under the fence only for the rows applied since, plus row counts, the audit chain tail and head; after cut-over the full phase-8 checksum runs again on a snapshot of the destination taken at cut-over against the frozen source, and a mismatch keeps the source rows and alerts.
- **No orphaned replication objects**: deterministic names per move, a marker table on each shard, teardown that works when either shard is down, and a per-shard janitor singleton that drops any move publication, subscription or slot whose move has ended. WAL retention is bounded by `max_slot_wal_keep_size`, and the mover aborts well before it is reached.
- **DDL lockout**: `rustdrive migrate` refuses to run on a shard that takes part in an online move (logical replication does not replicate DDL), unless told to abort the moves first.
- **Prerequisites and fallback**: an online move checks `wal_level = logical`, free slots and senders, apply workers, a bounded `max_slot_wal_keep_size`, a TLS replication path and PostgreSQL ≥ 16 on both shards; when any is missing, `--mode auto` falls back to the phase-8 fenced move (within its budget) and `--mode online` refuses, naming what is missing.
- **Security**: a dedicated replication role with `LOGIN REPLICATION` and `SELECT` on the published tables only, TLS `verify-full` between shards, credentials only from `*_file` secrets, and replication DDL only from worker nodes that run the mover.
- **Observability** (contract first in `deploy/observability/metrics.yaml`): replication lag in bytes and seconds, retained WAL, table sync states, apply errors, fence attempts, orphaned replication objects; dashboards and alerts.
- **Testing**: two shards with `wal_level = logical` in CI and kind; chaos (subscriber killed mid-sync, a slot over its WAL limit, the mover killed in every online step), an online move under load, and an isolation check that no other tenant's row reaches the destination.
- **Contract of phase 8's expand step**: the legacy per-shard `rate_limits` and `ipfs_worker_heartbeats` tables are dropped (phase-8 open question 8).

## Non-goals

- Sharding proxies, Citus, or splitting a tenant across shards (phase 8 non-goals stand).
- Automatic rebalancing: moves stay operator decisions.
- Moving a tenant without a network path between the two shard servers (a mover-streamed variant is backlog, open question 1 in [streams.md](streams.md)).
- Replicating sequences with PostgreSQL 19's sequence synchronization: sequences are advanced at cut-over as in phase 8.
- Schema changes during a move, online DDL, or zero-downtime major-version upgrades of a shard.
- Multi-region placement (backlog).

## Capabilities

### New Capabilities

- `online-tenant-move`: the online mode of a tenant move: initial sync and streaming, the short fence and its budget, verification, cut-over, abort and fallback to the fenced move, the DDL lockout, isolation of the replicated rows.
- `shard-replication`: what shards need and expose for online moves: replication prerequisites and their probe, the replication role, TLS and secrets, WAL retention limits, cleanup of replication objects, replication observability, the two-shard test topology with logical replication.

### Modified Capabilities

None. Phase 8's `tenant-move`, `tenant-sharding` and `shard-operations` are not archived yet and are not edited; the fenced move keeps its requirements and the new capabilities state what the online mode adds.

## Impact

- `crates/application`: online steps in `tenancy/moves/**` (`online/{mod,sync,catchup,quiesce,final_sync,post_verify}.rs`), mode selection and fallback, the `TenantReplicator` port and its fake.
- `crates/adapters/postgres`: `postgres/src/moves/logical/**` (publication, subscription, progress, teardown, prerequisites probe), incremental verification, the replication janitor, the migrate guard; the job-claim residency hunk gains the claims pause.
- `crates/bin/rustdrive`: `move.online.*` and `database.shards.<id>.{replication_url,move_admin_url}` (each with `_file`), `--mode` and `--verify` on `admin tenant move`, `migrate --abort-online-moves`, the janitor's wiring.
- Migrations: shard `migrations/1200–1239` and `1290–1299`, catalog `migrations-catalog/1240–1259` and `1285–1289`.
- `deploy/kind`, `deploy/helm`, `.github/workflows/online-move.yml`, `loadtest/chaos/`, `deploy/observability/metrics.yaml`, `deploy/dashboards`, `deploy/alerts`.
- Docs: `docs/architecture.md` (decision log and the sharding subsection), `docs/ops/sharding/online-moves.md` (new), `docs/ops/sharding/moves.md`, `docs/operations.md`, `docs/ops/chaos.md`.
