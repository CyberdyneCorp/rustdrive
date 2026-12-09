# Proposal

Phase 8 · Tenant sharding ([ROADMAP.md](../../../ROADMAP.md)). About 3 weeks. It depends on phase 7 (`phase-7-scale-ops`): the per-shard design reuses phase 7's dedicated singleton lock pool, read replica pool and consistency tokens, per-role readiness, metrics contract, Helm chart, kind environment and load and chaos harness.

## Why

Phase 7 scales every stateless role horizontally, but every tenant still writes to one PostgreSQL primary. That primary is the last vertical limit on write throughput, storage, vacuum and backup time, and the blast radius of a database failure is the whole installation. Phase 8 removes that limit by placing each tenant entirely on one of several PostgreSQL clusters (shards), with a small catalog database that maps tenants to shards.

## What Changes

- Add a **catalog database**: the shard registry, tenant placements (organization, object-key prefix, shard, placement epoch), routing keys for entry points that do not know their tenant (share-link and file-request token hashes, access-key IDs, site slugs), tenant moves, and the two installation-wide tables that have no tenant (`rate_limits`, `ipfs_worker_heartbeats`).
- **Tenant-per-shard routing at the application level**: each request resolves its tenant, then the tenant's shard, then runs every use case on that shard's ports. The router is the only place that chooses a database; the 440 `UnitOfWork::begin` call sites do not change.
- A **database-enforced tenant gate** on every shard (`tenant_residency` and a gate function every tenant-bound transaction calls), so a request for tenant A can never read or write on a shard that does not own A, even with a stale routing cache.
- **Per-shard runtime**: one worker runtime (job runner, singletons, audit writer, webhook dispatcher, lock pool) per shard in every worker process, one `LISTEN` connection, SSE hub and cache invalidator per shard, an optional read replica per shard, per-shard readiness and metrics labels.
- **Per-shard event sequences**: every shard keeps its own `events.seq`; a tenant's sequence numbers are preserved when it moves, so change-feed cursors, SSE `Last-Event-ID` and webhook positions keep working. **BREAKING** (database): `events`, `audit_log` and `audit_pending` are re-keyed by tenant.
- **Onboarding placement**: a new organization's tenant is placed by policy (weighted least-tenants among shards that accept new tenants) or pre-placed by an operator.
- **Tenant moves** between shards: a resumable move state machine with a write fence, drain, copy, verification (row checksums and the tenant's audit chain), cut-over and source cleanup. Phase 8 ships the **fenced move** (the tenant stays readable; its writes get a retryable 503 for the copy). The online move (copy and catch-up while writes continue) is designed here and recommended for phase 9 (open question 1 in [streams.md](streams.md)).
- **Operations**: `rustdrive migrate` across the catalog and every shard, operator commands for shards, tenants and moves, cross-shard reports with partial results, per-shard backups and a catalog rebuild from the shards, a two-shard Helm, kind and load/chaos topology.
- **Configuration**: `database.*` becomes `database.catalog` plus `database.shards.<id>`, with every secret as a `*_file`. A configuration with only `database.url` keeps working as one shard (`s0`) with the catalog in the same database.

## Non-goals

- Citus or any distributed-SQL extension (rejected in [design.md](design.md)), and sharding proxies such as PgDog or pgcat.
- Sharding RustFS, Pyloros, IPFS, Arweave or the KMS. They stay shared; object keys stay `t/{short_id}/…`.
- Splitting one tenant across shards. A tenant is the unit of placement, and the largest tenant must fit one cluster.
- Automatic rebalancing. Moves are started by an operator.
- The online (logical-replication) tenant move, unless the owner keeps it in phase 8 (open question 1); the design is in this change so phase 9 does not reopen it.
- Row-level security as defence in depth (open question 9).
- Multi-region placement and data-residency policies (backlog).
- Cross-tenant REST endpoints. Tenant admins keep tenant-scoped APIs; operator views are CLI commands.
- Dropping the legacy per-shard `rate_limits` and `ipfs_worker_heartbeats` tables (phase 9, expand and contract).

## Capabilities

### New Capabilities

- `tenant-sharding`: the catalog, tenant placement and routing, the tenant gate, per-shard runtime (jobs, singletons, events, SSE, replicas), per-shard sequences and cursors, migrations and readiness across shards, failure isolation, configuration.
- `tenant-move`: moving a tenant between shards: fence, drain, copy, verification, cut-over, abort and source cleanup.
- `shard-operations`: operator commands, cross-shard reports, backups and catalog rebuild, per-shard observability, the two-shard deployment and test topology.

### Modified Capabilities

None. Requirements of `tenancy`, `change-feed`, `background-jobs` and `audit-log` keep their behaviour per tenant; the new capabilities state what changes across shards. Phase 2–7 capabilities are not archived yet and are not edited.

## Impact

- `crates/domain`: `ShardId`, `Placement`, `PlacementEpoch`, `Residency`.
- `crates/application`: the `TenantDirectory` port (catalog), `TenantRouter` (one router point), shard-bound `Services` sets, the move use cases (`application/src/tenancy/moves/**`), provisioning through the catalog, routing-key reservation in the share-link, file-request, access-key and site use cases.
- `crates/adapters/postgres`: the catalog adapter (`postgres/src/catalog/**`), `PgUnitOfWork::for_tenant` with the gate, per-shard pools and identity check, the per-shard migrator and the catalog migrator, the residency filter in every cross-tenant query, the move copier and checksums.
- `crates/interfaces/{http,s3,webdav,mcp,sites}`: `AppState` holds the router instead of one `Services`; an extractor yields the tenant's services after authentication; anonymous entry points resolve routing keys; two new 503 codes, `tenant_moving` and `shard_unavailable`; the consistency token gains the placement epoch.
- `crates/bin/rustdrive`: shard configuration, per-shard worker runtimes and event buses, readiness, `rustdrive migrate` across shards, `rustdrive admin shard|tenant|catalog` commands.
- Migrations: shard migrations `1100–1149` and `1190–1199`, catalog migrations `1150–1189` in a new `migrations-catalog/` directory.
- `deploy/helm`, `deploy/kind`, `loadtest/`, `deploy/observability/metrics.yaml`, `deploy/dashboards`, `deploy/alerts`: two-shard topology, shard-down and move-under-load scenarios, `shard` labels.
- Docs: `docs/architecture.md` (scale section, including the stale PgBouncer line), `docs/operations.md`, `docs/audit.md`, `docs/api/conventions.md`, new operator guides under `docs/ops/sharding/`.
