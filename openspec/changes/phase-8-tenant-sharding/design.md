# Design

## Context

Every tenant-scoped table already carries `tenant_id` and keys on `(tenant_id, id)`, and every foreign key includes `tenant_id`, so no row joins two tenants (migration 0002's rule). No request reads two tenants' data. That makes a tenant the natural unit of placement: if each tenant lives entirely on one PostgreSQL cluster, every transaction stays single-database, and the features that depend on one database keep working unchanged on each shard: session advisory locks for singletons and job-kind caps (`postgres/src/singleton.rs`), `LISTEN/NOTIFY` wake-ups (`postgres/src/event_bus.rs`), `FOR UPDATE SKIP LOCKED` job claims (`postgres/src/jobs.rs`), the events safe watermark (0250) and the audit triggers (0100, 0101).

What does not fit today is everything installation-wide: six tables without `tenant_id` (`tenants`, `rate_limits`, `audit_pending`, `webhook_dispatch_state`, `ipfs_worker_heartbeats`, `schema_meta`), global unique keys that anonymous entry points look up without knowing the tenant (`share_links.token_hash`, `file_requests.token_hash`, `access_keys.key_id`, `sites.slug`, `tenants.org_id`, `tenants.short_id`), the global `events.seq` bigserial that the change feed, SSE, the webhook dispatcher and the audit writer read by range, and the single `Services` value every interface holds (`AppState.services`). References: [docs/architecture.md](../../../docs/architecture.md) (decisions D1, D4, D6, D9; "Storage pipelines & horizontal scale"), phase 7's [streams.md](../phase-7-scale-ops/streams.md) decisions S2, S3, S7, S10, S12.

## Goals / Non-Goals

**Goals:**
- Place each tenant on one of N ≥ 1 PostgreSQL shards, with one code path for N = 1 and N > 1.
- Make cross-tenant access through routing impossible by construction and verified by the database, not only by routing correctness.
- Keep one shard's failure to its own tenants.
- Move a tenant between shards with verification and a bounded, retryable write outage, and design the online variant.
- Keep cursors, consistency tokens, audit chains and anchors valid across a move.

**Non-Goals:** Citus or sharding proxies; sharding RustFS, Pyloros, IPFS, Arweave or the KMS; splitting a tenant; automatic rebalancing; multi-region; row-level security (see [proposal.md](proposal.md)).

## Decisions

The decision IDs T1–T26 are defined in [streams.md](streams.md) section 0.2, which is the contract every stream follows. This section explains the design they add up to.

### Tenant-per-shard at the application level, not Citus (T1)

Citus distributes tables by a column and routes queries through a coordinator. Rustdrive would lose or have to rebuild:

| Feature Rustdrive depends on | Why it breaks under Citus |
| --- | --- |
| Session advisory locks for singletons and job-kind caps (phase 1 task 9.2, phase 7 S2/S3) | Advisory locks are per node: a lock taken through the coordinator does not exclude work routed to workers, and session locks need a session-pinned connection to one node |
| `LISTEN/NOTIFY` (D9, phase 5 B4) | Notifications are local to the node that runs the `NOTIFY`; a commit on a worker does not reach listeners on the coordinator |
| `FOR UPDATE SKIP LOCKED` job claims across tenants (D6) | Row locks on distributed tables are supported only for single-shard router queries; the cross-tenant claim (`jobs_due`) is multi-shard |
| Triggers (`audit_enqueue` 0101, `audit_check_link` 0100, the blob refcount trigger 1000, `s3_multipart_orphans`) | Triggers on distributed tables need `citus.enable_unsafe_triggers` and run per shard without cross-shard guarantees |
| The events safe watermark (`pg_current_xact_id`, the writer advisory lock in 0250) | Transaction IDs and advisory locks are per worker node; a global watermark needs a distributed snapshot Citus does not expose |
| `SECURITY DEFINER` audit functions and role grants (0100) | Grants and functions must be propagated to every worker; the audit-writer role separation becomes an operational burden |
| Managed PostgreSQL | Citus is not available on most managed offerings; tenant-per-shard needs only stock PostgreSQL ≥ 15 |

Tenant-per-shard keeps every transaction on one stock PostgreSQL. Also rejected: schema-per-tenant or database-per-tenant (catalog bloat, N migrations per tenant, connection explosion with thousands of tenants), hash-spreading one tenant's rows (breaks single-database transactions), and sharding proxies (PgDog, pgcat: transaction pooling breaks session locks and `LISTEN`, as phase 7 S7 found for PgBouncer, and adds a hop that knows nothing about tenants).

### Catalog database (T2, T3)

A small PostgreSQL database with its own schema `rustdrive_catalog` and its own migration set (`migrations-catalog/`, numbered 1150–1189; the catalog pool sets `search_path = rustdrive_catalog`, so sqlx keeps a separate `_sqlx_migrations`). In single-database mode the schema lives in shard `s0`'s database. It holds no tenant content and no key material:

| Table | Content |
| --- | --- |
| `shards` | `id`, `state` (`active`, `draining`, `retired`), `accepts_tenants`, `weight`, `created_at` |
| `tenant_placements` | `tenant_id` PK, `org_id` UNIQUE, `short_id` UNIQUE, `shard_id`, `epoch`, `state` (`provisioning`, `active`, `moving`), timestamps |
| `routing_keys` | `(kind, key)` PK, `tenant_id`, `created_at`; kinds `share_link`, `file_request` (token hashes, hex), `access_key` (key ID), `site_slug` |
| `tenant_moves` | the move state machine (T16): from, to, mode, step, lease, verification report, error |
| `rate_limits` | moved from the shards: its keys are client addresses known before a tenant (0420's comment) |
| `ipfs_worker_heartbeats` | moved from the shards: the "one sidecar worker" rule is installation-wide (phase 6 C7) |
| `catalog_meta` | installation ID, created-by version |

The six tables without `tenant_id` are placed as follows (T3): `tenants` stays on each shard as the foreign-key target and holder of the wrapped KEK and tenant secrets, while its `org_id` and `short_id` uniqueness moves to `tenant_placements` (the catalog is the authority; `short_id` is the RustFS prefix `t/{short_id}/`, so two shards must never issue the same one). `rate_limits` and `ipfs_worker_heartbeats` move to the catalog. `audit_pending` stays per shard and gains `tenant_id`. `webhook_dispatch_state` stays per shard: one dispatcher per shard. `schema_meta` stays in every database and gains the shard identity rows `shard_id` and `installation_id`.

Correctness never depends on the catalog alone. Shard residency (below) is the source of truth for which tenants a shard owns; placements and routing keys can be rebuilt from the shards (`rustdrive admin catalog rebuild`). Only the shard registry and move history live solely in the catalog.

### One router point and shard-bound services (T4)

`UnitOfWork::begin()` takes no tenant, and changing 440 call sites in 174 files would touch every phase's code. Instead, every PostgreSQL-backed port in `Services` (`uow`, `audit`, `search`, the Postgres `authz` backend, `relationships`) is built per shard, and the router hands a use case the services of its tenant's shard:

```text
request → authenticate (org / token hash / key ID / slug)
        → TenantDirectory (catalog, cached)  → tenant, shard, epoch
        → TenantRouter::services(tenant)     → Services { uow: shard uow bound to tenant, … }
        → use case (unchanged)               → every begin() enters the tenant gate on that shard
```

- Port `TenantDirectory` (`application/src/ports/tenant_directory.rs`): `placement(tenant)`, `by_org(org)`, `route(kind, key)`, `reserve_route`, `release_route`, `provision(org, policy)`, `shards()`. Adapters: `PgTenantDirectory` (`postgres/src/catalog/`), `FakeTenantDirectory`, and a caching decorator (`application/src/tenancy/directory_cache.rs`, moka, TTL 30 s, invalidated by the catalog's `rustdrive_placements` notifications).
- `TenantRouter` (`application/src/tenancy/router.rs`) owns `BTreeMap<ShardId, ShardServices>` and returns `TenantServices` (a `Services` whose `uow` is `PgUnitOfWork::for_tenant(tenant, epoch)`). It is the only code that picks a shard for a tenant.
- `AppState` loses its `services` field; it holds the router and the authenticator. An extractor (`interfaces/http/src/auth/extractor.rs`) yields `(RequestContext, TenantServices)` after authentication. Removing the field makes any interface path that skips routing a compile error.
- Workers are shard-bound, not tenant-bound: each shard's runtime gets that shard's `Services`, and its cross-tenant queries go through the residency filter (T5).

### The tenant gate: residency enforced by each shard (T5)

Every shard has `tenant_residency (tenant_id PK, state, epoch, changed_at)` with states `importing`, `active`, `fenced`, `departed`, and a SQL function `rustdrive_enter_tenant(tenant, epoch)`:

1. `pg_advisory_xact_lock_shared(0x5244_0005, key(tenant))`: shared locks never conflict, so tenants' transactions never wait on each other (the pattern of the events writer lock, 0250).
2. Reads the residency row. `active` with a matching or older epoch → sets `rustdrive.tenant` for the transaction and returns. `fenced` → sets `transaction_read_only = on`, so reads proceed and the first write fails (SQLSTATE 25006 → `tenant_moving`, 503, `Retry-After`). `importing`, `departed` or missing → raises `RD001` (`tenant_not_here`).

`PgTenantUnitOfWork::begin` calls it right after `BEGIN`, pipelined. On `tenant_not_here` the router drops the cached placement, re-reads the catalog and retries the begin once on the new shard (nothing was written, so the retry is safe). A request for tenant A can therefore only touch a shard whose own data says it owns A, whatever the router's cache believes. Every shard-bound cross-tenant writer (job claims, every singleton, the dispatcher, the audit writer, the outbox relay, blob GC and reconciliation) filters to `active` tenants and calls `rustdrive_gate_tenant(tenant, allow_fenced)` per tenant before writing; only the drain tasks (audit writer, webhook dispatcher, outbox relay) pass `allow_fenced`. Key invariant: **RustFS objects are deleted only by the shard where the tenant is `active`**, because the phase-7 object-key lock (S9) excludes uploads only within one database.

The fence takes `pg_advisory_lock(0x5244_0005, key(tenant))` exclusively with a `lock_timeout`: it waits for every in-flight gated transaction of the tenant, blocks new ones for the moment it takes to flip the row to `fenced`, then releases.

### Per-shard runtime (T11, T12, T14)

- **Workers**: every worker process runs one runtime per shard it serves (`worker.shards`, default all): job registry, runner, singleton runner, lock pool (`database.shards.<id>.lock_connections`), audit writer and webhook dispatcher. Advisory locks are per database, so the lock names do not change and each shard elects its own leaders. Pool sizing is checked per shard. Catalog-level singletons (`catalog.routes_reconcile`, `catalog.rate_limits_purge`, `tenants.mover`) lock on the catalog database.
- **Events**: one `PgEventBus` (one `LISTEN` connection), one SSE `WatchHub`, one decision-cache invalidator and one access-key revocation follower per shard per process; a catalog listener on `rustdrive_placements` invalidates placements and ends the SSE streams of a tenant whose placement changed, so clients reconnect with `Last-Event-ID` to the new shard.
- **Replicas**: `database.shards.<id>.replica_url` (phase 7 S7 per shard).

### Per-shard sequences and cursors that survive moves (T9, T10)

Each shard keeps its own `events_seq_seq` and safe watermark. A tenant's events keep their numbers when it moves, and the destination's sequence is advanced to at least the source's last value at cut-over, so the tenant's numbers stay unique and increasing. That requires re-keying: `events` PK `(tenant_id, seq)`, `audit_log` unique `(tenant_id, event_seq)`, `audit_pending (tenant_id, event_seq)` and the writer's join on both columns. Imported events carry `moved_in = true`; the webhook dispatcher and the audit enqueue trigger skip them (they were dispatched and chained on the source before the fence drained), while the change feed returns them. The audit hash includes `eventSeq` (`audit/chain.rs`), and because numbers are preserved, a copied chain verifies byte for byte.

So change-feed cursors (`"{seq}:{at}"`, signed per tenant), SSE `Last-Event-ID`, `FeedPosition` and webhook positions need no shard or epoch component. The phase-7 consistency token does: an LSN means nothing on another shard. It becomes `e{epoch}:{lsn}`; a token without an epoch is epoch 1; a token whose epoch is not the tenant's current one reads the primary.

### Provisioning and placement (T8)

The first request of an organization: (1) catalog `INSERT … ON CONFLICT (org_id) DO NOTHING` a `provisioning` placement with a fresh `short_id` and the shard the policy picks; (2) on that shard, insert `tenants`, the first KEK, residency `active` and `tenant.created` in one transaction (idempotent through `insert_if_absent`); (3) catalog: placement `active`. A crash after (1) leaves a `provisioning` row that the next request completes. Policy: weighted least-tenants among `active` shards with `accepts_tenants` (`tenancy.placement = least_tenants`), or the shard an operator pre-placed with `rustdrive admin tenant place --org <org> --shard <id>`.

### Routing keys for anonymous and credential entry points (T7)

Share links, file requests, S3 and WebDAV credentials and sites resolve a key with no tenant. Creating one reserves the key in `routing_keys` first, then commits on the shard; a failed shard commit releases the reservation, and `catalog.routes_reconcile` removes reservations with no shard row after an hour and restores missing ones. The shard re-checks the hash and tenant on every lookup, so a stale route can only produce the 404 an unknown key gives today. Site-slug uniqueness moves to the catalog. Confirmation tokens stay per shard: their callers are authenticated, so the tenant is known.

### Migrations and readiness across shards (T13)

`rustdrive migrate` applies catalog migrations, then each shard's (up to four in parallel), each under sqlx's own advisory lock, and reports per shard; it exits non-zero if any fails and is idempotent. At connect, each shard pool checks `schema_meta.shard_id` and `installation_id` against its configuration and refuses to route on a mismatch. Readiness probes become `catalog` and `shard:<id>`. `/readyz` answers 503 only when the catalog is unreachable or no shard is usable; a down or schema-behind shard marks itself unavailable, its tenants get 503 `shard_unavailable` with `Retry-After`, and `rustdrive_shard_ready{shard}` drops to 0. After three consecutive connection failures a shard fails fast for 5 s, so request tasks do not pile up on the 3 s acquire timeout.

### Fenced tenant move (T16–T18)

`tenants.mover` (a catalog singleton) drives one row of `tenant_moves` through idempotent steps; every step records its completion, so a crashed mover resumes where it stopped:

| Step | Action | Failure handling |
| --- | --- | --- |
| `planned` | Validate: both shards `active`, same schema version set, tenant `active` on the source, the destination holds no rows of the tenant it must keep (no residency, or one the departed purge may delete: a shard the tenant left keeps its rows for the retention), estimated copy time within `move.max_fenced_seconds` (else `--force`) | Refuse; nothing changed |
| `preparing` | Destination residency `importing` (epoch + 1); no rows yet | Abort: delete the residency row |
| `fencing` | Exclusive gate lock on the source (`lock_timeout` 10 s, 3 attempts), residency `fenced`; catalog placement `moving` | Lock timeout: retry, then abort (source back to `active`) |
| `draining` | Wait until the tenant has no `running` job, no `audit_pending` row, no pending outbox entry (only when an outbox relay delivers it, `authz.backend = "pyloros"`; without one the entries are copied, see `copying`), and the source dispatcher is past its last `seq`; bounded by `move.drain_timeout` (default 120 s) | Timeout: abort, unfence |
| `copying` | For each table of the manifest (T17), in foreign-key order: `COPY (SELECT … WHERE tenant_id = $1) TO STDOUT (FORMAT binary)` on the source into `COPY … FROM STDIN` on the destination, with `rustdrive.tenant_import = on` so import guards skip the audit enqueue trigger; audit tables through the destination's `audit_url`, where the `audit_check_link` trigger re-checks every link as rows arrive. Then advance the destination's `events_seq_seq` and identity sequences to at least the source's. `relationship_outbox` (identity primary key) is copied without `id`, in `id` order, so the destination numbers the entries in their delivery order and they cannot collide with another tenant's; its checksum leaves `id` out | Any error: abort; the destination is purged (it is `importing`, so nothing else saw it) |
| `verifying` | Per table: row count and an order-independent checksum over the row text on both sides; the tenant's audit chain re-verified on the destination from seq 1 and its head equal to the source's; checkpoints and anchors equal | Mismatch: abort with the report stored in `tenant_moves.verification` |
| `cutting_over` | Destination residency `active` and an audited `tenant.moved` event (from, to, epoch) appended to the tenant's chain on the destination; catalog placement `shard = to`, `epoch + 1`, `active`, `NOTIFY`; source residency `departed` | Each write is idempotent; the step repeats until all of them are recorded. From here there is no abort, only a reverse move |
| `cleanup_pending` | Source rows stay inert behind the gate for `move.source_retention_hours` (24) | — |
| `done` | `tenants.departed_purge` (per-shard singleton) deletes the rows in reverse foreign-key order in batches; audit rows through `rustdrive_purge_departed_audit`, a `SECURITY DEFINER` function that refuses unless the tenant is `departed` past retention, so no role gains `DELETE` on a live chain. RustFS is never touched | Resumes per batch |

`rustdrive admin tenant move-abort` is accepted until `cutting_over`. Abort always returns to a state where the source is `active` and the destination holds nothing of the tenant. During the fence the tenant's reads keep working, writes get `tenant_moving` (503, `Retry-After: 5`), its SSE streams end at cut-over, tus `PATCH` requests are retried by clients from the stored offset, and S3 and WebDAV clients see 503 (both retry). Blob rows move; objects do not, because keys do not contain the shard. The wrapped KEK and tenant secrets move verbatim under the same KMS master key, and Pyloros relationships are keyed by IDs that do not change.

### Online move (designed here; recommended for phase 9)

The online variant replaces only the `copying` step, so the fence covers seconds instead of the whole copy: before fencing, a publication on the source with a row filter per table (`WHERE (tenant_id = '…')`, PostgreSQL ≥ 15; every table's replica identity is its primary key, which includes `tenant_id` after T9) and a subscription on the destination (`copy_data = true`, `origin = none`) copy and then stream the tenant's rows. The apply worker runs with `session_replication_role = replica`, so destination triggers do not fire. After the fence and drain, the mover reads the source's `pg_current_wal_lsn()` and waits until the slot's `confirmed_flush_lsn` passes it, then verifies, cuts over and drops the subscription, publication and slot. Prerequisites: `wal_level = logical` on every shard, a replication role, a network path from each shard to the others, and `max_slot_wal_keep_size` so an abandoned slot cannot fill the source disk (abort drops the slot). These are operational changes the reference deployments do not have yet, which is why open question 1 recommends phase 9.

### Cross-shard operations, backups and observability (T20–T22)

Operator commands: `rustdrive admin shard list|add|set|drain`, `rustdrive admin tenant list|show|place|move|move-status|move-abort`, `rustdrive admin catalog init|rebuild|reconcile`. Tenant lists come from the catalog; reports (usage, job backlog, audit verification) fan out per shard with a per-shard timeout and return partial results with `shards_failed`. Backups are per shard and catalog (PITR each); restore rules are in `docs/ops/sharding/backups.md`, including rebuilding the catalog from residency. Metrics gain a `shard` label on pool, replica, job, singleton and readiness series, plus `rustdrive_shard_ready{shard}`, `rustdrive_catalog_ready`, `rustdrive_tenant_moves{state}`, `rustdrive_tenant_move_step_seconds{step}`, `rustdrive_tenant_fenced_seconds`, `rustdrive_routing_cache_requests_total{result}` and `rustdrive_routing_retries_total`; never a tenant label.

### Configuration (T15)

```toml
[database.catalog]
url_file = "/run/secrets/catalog-url"
max_connections = 8

[database.shards.s0]
url_file = "/run/secrets/s0-url"
audit_url_file = "/run/secrets/s0-audit-url"
replica_url_file = "/run/secrets/s0-replica-url"   # optional
max_connections = 24
lock_connections = 32
```

Shard IDs match `^[a-z][a-z0-9]{0,15}$` so environment variables (`RUSTDRIVE_DATABASE__SHARDS__S1__URL_FILE`) map back losslessly. Only `database.url` (and `audit_url`, `replica_url`) set: single-database mode, shard `s0` with the catalog schema in its database. Setting both forms is a configuration error. Every shard in the catalog that is not `retired` must have a URL in the configuration, or that shard is unavailable and readiness says so.

## Ports and adapters

| Use case | Ports | Adapters |
| --- | --- | --- |
| Routing and provisioning | `TenantDirectory`, `UnitOfWork` (per shard), `Kms` | `PgTenantDirectory`, caching decorator, `PgUnitOfWork::for_tenant` |
| Anonymous entry points | `TenantDirectory::route`, shard repositories | as above |
| Tenant move | `TenantDirectory`, `TenantMover` (copy, checksum, sequences), `AuditLog` (verify), `SingletonLock` (catalog) | `PgTenantMover` (`postgres/src/moves/`), `PgAuditLog`, `PgSingletonLock` on the catalog pool |
| Departed purge | `TenantMover::purge_departed`, `SingletonLock` | `PgTenantMover` |
| Reports | `TenantDirectory`, per-shard `UnitOfWork` | as above |

## Risks / Trade-offs

| Risk (register) | Mitigation in this change |
| --- | --- |
| Audit chain contention or forks across nodes (phases 1, 7) | One audit writer per shard (each shard's own advisory lock); chains are per tenant and a tenant lives on one shard; the move copies chains verbatim, the link trigger re-checks every link on import, and verification compares heads; `audit verify` runs for every tenant after the move test and the chaos run |
| Large files through API nodes (phases 1, 7) | Unchanged per node; sharding removes the database ceiling, not the streaming path; the two-shard load test keeps phase 7's thresholds |
| Convergent encryption reveals "same file" within a tenant (1) | Dedup stays per tenant; `short_id` uniqueness is enforced by the catalog, so two shards never share an object-key prefix |
| Cross-tenant leak through routing (new) | The gate on every shard, the shard identity check at connect, the compile-time removal of `AppState.services`, the two-shard isolation sweep and the routing probe test |
| GC deletes an object a moved tenant still uses (new) | GC and reconciliation run only for `active` tenants; departed purge never touches RustFS |
| A move loses or duplicates writes, events or webhook deliveries (new) | Fence plus drain before copy; checksums and audit heads verified under the fence; `moved_in` events skipped by the dispatcher and the audit trigger; abort before cut-over always restores the source |
| Catalog outage stops every tenant (new) | Placements cached for 30 s and served stale on catalog errors (the shard gate keeps stale entries safe); routing keys are needed only by anonymous and credential paths; the catalog is small and runs with its own HA; it can be rebuilt from shards |
| The `events` re-key is a long migration on large installations (new) | Built online: `CREATE UNIQUE INDEX CONCURRENTLY` then `ADD CONSTRAINT … USING INDEX` in a separate migration, documented with expected durations |
| One more round trip per transaction (the gate) | Pipelined with `BEGIN`; the listing p99 budget (150 ms) is re-measured on two shards in the gate |

## Migration Plan

1. Deploy the phase-8 binary in single-database mode; `rustdrive migrate` creates the catalog schema in the existing database and re-keys `events`, `audit_log` and `audit_pending`; `rustdrive admin catalog init` registers `s0`, writes its identity rows and back-fills placements, residency and routing keys.
2. Add a shard: provision a database, `rustdrive admin shard add s1 --url-file …` (writes its identity rows and migrates it), add it to the configuration, roll the pods. New tenants are placed by policy.
3. Optionally move the catalog to its own database (`catalog init --from s0`), then move tenants with `rustdrive admin tenant move`.

Rollback: before any tenant is placed on a second shard, the previous binary still runs against `s0` (new tables and columns are additive; the re-keyed constraints accept the same rows). After that, rollback means moving tenants back to `s0` first.

## Open Questions

See [streams.md](streams.md) section 1; each has a recommended answer that the plan assumes.
