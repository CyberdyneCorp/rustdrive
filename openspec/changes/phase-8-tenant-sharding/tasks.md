# Tasks

Decision IDs (T1–T26) are in [streams.md](streams.md) section 0.2. Every group lands its own tests and docs.

## 1. Contracts

- [x] 1.1 Add `ShardId` (`^[a-z][a-z0-9]{0,15}$`), `PlacementEpoch`, `Placement`, `Residency` and `RoutingKeyKind` to the domain, and the `TenantDirectory` port with `FakeTenantDirectory` (T4); verify the shard-ID grammar round-trips through environment-variable names and the fake passes the directory contract tests
- [x] 1.2 Add the configuration `database.catalog.*`, `database.shards.<id>.*` (`url`, `audit_url`, `replica_url`, each with `_file`, pool sizes, `replica_max_wait_ms`), `worker.shards`, `tenancy.placement`, `move.*`, with the single-database form mapped to shard `s0` (T15); verify defaults, `_file` secrets, redaction in `config` output, and that setting both forms fails naming both settings
- [x] 1.3 Add shard migrations 1105–1109: `tenant_residency` back-filled `active` for every tenant, `rustdrive_enter_tenant` and `rustdrive_gate_tenant` (namespace `0x5244_0005`), and the `schema_meta` identity keys (T5, T13); verify on a database migrated with phase-7 data the gate's three outcomes (`active`, read-only under `fenced`, `RD001` otherwise), that shared gate locks of two transactions never wait on each other, and that a second run applies nothing
- [x] 1.4 Add the catalog migration set `migrations-catalog/` 1150–1159 (`shards`, `tenant_placements`, `routing_keys`, `tenant_moves`, `rate_limits`, `ipfs_worker_heartbeats`, `catalog_meta`) and the catalog migrator on schema `rustdrive_catalog` (T2); verify it applies into an empty database and into a shard's database without touching the shard's `_sqlx_migrations`
- [x] 1.5 Add `TenantRouter`, `ShardServices`, `TenantServices` and `PgUnitOfWork::for_tenant` signatures with single-shard implementations, and replace `AppState.services` with the router and an extractor (T4); verify every existing HTTP, S3, WebDAV, MCP and sites test passes unchanged on one shard
- [x] 1.6 Add the error codes `tenant_moving` and `shard_unavailable` (503 with `Retry-After`) to the API conventions and OpenAPI document; verify the problem-document tests
- [x] 1.7 Fix the stale "primary + read replicas behind PgBouncer" line of `docs/architecture.md`'s scale section (phase 7 S7 dropped PgBouncer; done in the plan PR)
- [x] 1.8 Add the sharding subsection and the decision-log row to `docs/architecture.md`, `docs/ops/sharding/README.md` with the topology, and the `database.catalog` / `database.shards` rows of `docs/operations.md` (T26); verify `openspec validate --all --strict` and the docs link check

## 2. Catalog and placement

- [x] 2.1 Implement `PgTenantDirectory` (placements, routing keys, shard registry, `provision` with `ON CONFLICT (org_id)`) and the caching decorator invalidated by `rustdrive_placements` notifications (T2, T6); verify the directory contract tests on Postgres, cache invalidation within 2 s across two processes, and stale service on catalog errors
- [x] 2.2 Provision new tenants through the catalog with the placement policy and pre-placement (T8); verify weighted placement, pre-placement, a closed shard, ten concurrent first requests creating one tenant, and that a crash after the catalog insert is completed by the next request
- [x] 2.3 Enforce `org_id` and `short_id` uniqueness in the catalog; verify that a `short_id` collision across two shards is impossible (unique violation on the second placement)
- [x] 2.4 Move `rate_limits` and `ipfs_worker_heartbeats` reads and writes to the catalog (T3); verify the phase-2 rate-limit tests and the phase-6 sidecar readiness rule against the catalog
- [x] 2.5 Implement `rustdrive admin catalog init` (register `s0`, write identity rows, back-fill placements, residency and routing keys) and `catalog rebuild|reconcile` (T21); verify on a phase-7 database that init produces placements and routes for every tenant and key, that a rebuild restores a deleted placement, and that two shards claiming one tenant are reported, not guessed

## 3. Routing and the tenant gate

- [x] 3.1 Implement `PgTenantUnitOfWork` calling `rustdrive_enter_tenant` after `BEGIN`, the retry-once on `tenant_not_here`, and `tenant_moving` on a read-only violation (T5); verify a stale cache retry, reads allowed and writes refused under `fenced`, and refusal under `importing` and `departed`
- [x] 3.2 Check the shard identity (`schema_meta.shard_id`, `installation_id`) on connect and refuse routing on a mismatch (T13); verify a shard URL pointing at another shard's database is reported not ready and never routed to
- [x] 3.3 Reserve and release routing keys in the share-link, file-request, access-key and site use cases, and resolve them in the anonymous, S3, WebDAV and sites entry points (T7); verify each entry point across two shards, an unknown or revoked key's unchanged 404, a cross-shard slug conflict, and `catalog.routes_reconcile` removing a reservation whose shard commit failed
- [x] 3.4 Run the tenant isolation sweep on two shards (A on `s0`, B on `s1`) and add a routing probe that records every statement per shard pool and asserts that no request of tenant B runs a statement on `s0`; verify both fail when a route is deliberately mis-wired in a test build
- [x] 3.5 Document routing, routing keys, the gate and the isolation tests in `docs/ops/sharding/routing.md`

## 4. Per-shard runtime

- [x] 4.1 Run one worker runtime per served shard (registry, runner, singleton runner, lock pool, audit writer, webhook dispatcher) with per-shard pool sizing (T11); verify two workers serving two shards elect one holder per singleton per shard and a holder kill on `s0` moves only `s0`'s lock within 30 s
- [x] 4.2 Add the residency filter to job claims and every cross-tenant singleton query, with `allow_fenced` only for the audit writer, webhook dispatcher and outbox relay (T5); verify the residency sweep: with a tenant `importing`, `fenced` and `departed`, every registered singleton and job kind runs once and changes none of its rows or objects (drain tasks excepted under `fenced`)
- [x] 4.3 Run one event bus, SSE hub, decision-cache invalidator and revocation follower per shard, and the catalog placement listener that ends a moved tenant's SSE streams (T12); verify a permission removed on `s1` is denied on another node within 2 s, and an SSE stream ends at cut-over
- [x] 4.4 Attach an optional replica per shard (T14); verify read-after-create with a delayed replica on `s0` and no replica on `s1`
- [x] 4.5 Migrate the catalog and every shard in `rustdrive migrate`, with per-shard readiness probes, the fail-fast window, and `/readyz` semantics (T13); verify a schema-behind shard keeps `/readyz` 200 naming it while its tenants get `shard_unavailable`, and a catalog outage turns `/readyz` 503
- [x] 4.6 Document per-shard workers, pool sizing, events and readiness in `docs/ops/sharding/runtime.md`

## 5. Sequences and cursors

- [x] 5.1 Add shard migrations 1100–1104: `events.moved_in`, the `events` re-key to `(tenant_id, seq)` (unique index built concurrently, then the constraint swapped in a separate migration), `audit_log` unique `(tenant_id, event_seq)`, `audit_pending.tenant_id`, and the `rustdrive.tenant_import` guard in `audit_enqueue`; switch the audit writer's join, the webhook dispatcher and the event reader to them, skipping `moved_in` events in dispatch and audit enqueue (T9); verify the phase-1 audit and tamper tests, the phase-5 dispatch tests and the change-feed tests on the re-keyed schema, that an imported audited event enqueues nothing, and that two tenants may hold the same `seq` on one shard
- [x] 5.2 Add the placement epoch to the consistency token (`e{epoch}:{lsn}`, epoch-less tokens read as epoch 1) in the HTTP middleware, the client crate and the web `apiFetch` (T10); verify an old-epoch token reads the primary and a phase-7 token keeps working for a never-moved tenant
- [x] 5.3 Prove cursor continuity: a change cursor, an SSE `Last-Event-ID` and a webhook subscription span a move with no skipped or repeated event; document it in `docs/api/changes.md`

## 6. Tenant move

- [x] 6.1 Implement the move state machine in `tenant_moves` with the `tenants.mover` catalog singleton, step leases and resume (T16); verify that a mover killed in each step is resumed by another node
- [x] 6.2 Implement the fence and drain (exclusive gate lock with `lock_timeout`, running jobs, `audit_pending`, outbox, dispatcher position, `move.drain_timeout`); verify reads succeed and writes get `tenant_moving` during the fence, a long-running job times the drain out and aborts, and other tenants are unaffected
- [x] 6.3 Implement the table manifest with per-table copy rules and a test that fails when a shard table has no rule (T17); verify the test fails on a new table added in a scratch migration
- [x] 6.4 Implement the binary `COPY` pipeline, the import guard, the audit tables through the destination's audit role, and the sequence and identity advance (T16, T9); verify a tenant with every kind of row (the isolation-sweep seed) copies completely and its next event on the destination has a higher `seq` than every copied one
- [x] 6.5 Implement verification (row counts and checksums per table, audit chain re-verified with equal head, checkpoints and anchors equal) and document the audit chain across moves in `docs/audit.md`; verify a tampered destination row and a missing audit row each abort the move with a report naming the table
- [x] 6.6 Implement cut-over (with the audited `tenant.moved` event on the destination), abort and the fenced-time budget; verify the moved tenant's chain holds `tenant.moved` after its copied entries, abort in each step before cut-over leaves the source writable and the destination empty, a destination outage during copy aborts, and an over-budget move is refused without `--force`
- [x] 6.7 Implement `tenants.departed_purge` and `rustdrive_purge_departed_audit` (T18); verify rows are kept for the retention, then deleted with no blob-store call, and the API role cannot delete audit rows of an active tenant
- [x] 6.8 Add `rustdrive admin tenant move|move-status|move-abort`; verify the CLI end-to-end against compose with two shards
- [x] 6.9 Document moves, the fence budget, abort and cleanup in `docs/ops/sharding/moves.md`

## 7. Operations and observability

- [x] 7.1 Add `rustdrive admin shard list|add|set|drain` and `tenant list|show|place` (T20); verify `shard add` refuses a database that belongs to another shard
- [x] 7.2 Add cross-shard reports (usage, job backlog, audit verification) with per-shard timeouts and partial results; verify a report with one shard down lists the other shard's tenants and names the failed shard
- [x] 7.3 Add the `shard` label and the phase-8 metrics to the metrics contract and the code, and dashboards and alerts for shard down, a stuck move and a fence over budget (T22); verify the contract check, the scrape test with two shards and `promtool test rules`
- [x] 7.4 Document per-shard backups, restore and catalog rebuild in `docs/ops/sharding/backups.md` (T21); verify the documented catalog-rebuild procedure in a test that restores an older catalog after a move

## 8. Deployment and scale tests

- [x] 8.1 Add `database.catalog` and `database.shards` to the Helm chart with Secret references mounted as `*_FILE`, and run the migration Job across all databases (T25); verify helm-unittest for one and two shards and that no ConfigMap holds a connection string
- [x] 8.2 Add the two-shard kind topology (shard `s0` with its replica and the catalog database, shard `s1`), and the smoke test for one tenant on each shard; verify `kind_up.sh` and the smoke test
- [x] 8.3 Seed load-test tenants on both shards and add the shard-down and move-under-load chaos scenarios to `scale.yml`; verify one green nightly run with kind thresholds
- [x] 8.4 Document the two-shard topology and sizing in `docs/ops/helm.md` and `docs/ops/scaling.md`

## 9. Exit gate

- [ ] 9.1 Run the tenant isolation sweep and the routing probe on two shards; verify no answer and no statement crosses tenants
- [ ] 9.2 On the reference cluster with two shards, stop one shard's primary during the mixed scenario; verify only its tenants get `shard_unavailable`, the other shard's tenants see no 5xx beyond the retry budget, and recovery within 30 s
- [ ] 9.3 On the reference cluster, move a tenant under load; verify no lost upload, no repeated webhook delivery, cursor continuity, `audit verify` for every tenant, fenced time within budget, and p99 listing < 150 ms outside the fence
- [ ] 9.4 Run `openspec validate --all --strict`, `cargo clippy -D warnings` and the full test suite; verify they are green
- [ ] 9.5 Mark phase 8 in `ROADMAP.md` with links to the reference-run reports
