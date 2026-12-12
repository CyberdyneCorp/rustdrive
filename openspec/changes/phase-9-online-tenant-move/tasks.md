# Tasks

Decision IDs (L1–L22) are in [streams.md](streams.md) section 0.2; phase-8 decisions (T1–T26) in [phase 8's streams.md](../phase-8-tenant-sharding/streams.md). Every group lands its own tests and docs.

## 1. Facts and contracts

- [x] 1.1 Prove on two PostgreSQL 17 servers with `wal_level = logical` every replication behaviour the design relies on (row-filtered initial copy, `TRUNCATE` not published and why, replica-only triggers firing in table sync and apply while ordinary and foreign-key triggers do not, teardown with the publisher down, sync-slot names, origin progress after `pg_logical_emit_message`, slot invalidation at `max_slot_wal_keep_size`), in `postgres/tests/logical_facts.rs` run by `.github/workflows/online-move.yml`; verify the workflow is green and that each assertion fails when its setting is reversed
- [x] 1.2 Add `move.online.*` (lag thresholds, stable samples, fence lock timeout, max fence seconds and attempts, verify chunk rows, max sync hours, retained WAL fraction, post-verify timeout, per-shard concurrency, `allow_insecure_transport`) and `database.shards.<id>.{replication_url,move_admin_url}` with `_file` (L12, L22); verify defaults, `_file` secrets, redaction in `config` output, and that an insecure transport is refused outside the kind profile
- [x] 1.3 Add shard migrations 1200–1205 (1205: `move_markers`, L8): `move_replication`, `events_mark_moved_in` (`ENABLE REPLICA`), `move_applied_keys` with `rustdrive_move_track_applied` on every published table, `tenant_residency.claims_paused_at`, and the conditional grants to `rustdrive_replication` (L4, L8, L9, L12, L16); verify on a phase-8 database that they apply, a second run applies nothing, replica-only triggers never fire in a normal session, and the grants are skipped when the role is missing
- [x] 1.4 Add catalog migrations 1240–1244: the online steps in `tenant_moves.step`, `replication jsonb`, `fence_attempts`, `verify_mode` (L7); verify the catalog accepts every online step and refuses an unknown one
- [x] 1.5 Add `MoveMode`, `VerifyMode`, the online steps to the domain, and the `TenantReplicator` port (`probe`, `start`, `progress`, `emit_marker`, `applied_through`, `applied_keys`, `disable`, `enable`, `teardown`, `list_objects`) with `FakeTenantReplicator`; verify the port's contract tests on the fake
- [x] 1.6 Add the L18 metrics and the changed phase-8 entries to `deploy/observability/metrics.yaml` with their owning streams; verify `check_metrics_contract.py`
- [x] 1.7 Add the phase-9 decision-log row and the online move to the sharding subsection of `docs/architecture.md`, the `move.online.*` and shard-secret rows of `docs/operations.md`, and the skeleton of `docs/ops/sharding/online-moves.md`; verify `openspec validate --all --strict` and the docs link check

## 2. Logical replication adapter

- [x] 2.1 Generate the publication from the manifest (tenant filter per table, `tenants` on `id`, `publish = 'insert, update, delete'`), read it back and refuse any difference (L2, L3, L5); verify the read-back catches a missing table, an extra table, a wrong filter and `pubtruncate = true`
- [x] 2.2 Create the subscription with the L2 options through `move_admin_url`, report per-table sync states, lag in bytes and seconds, retained WAL, error and conflict counts, and emit metrics (L18); verify every table reaches `r` for the isolation-sweep seed tenant, writes during the sync arrive, events arrive `moved_in`, and no row of another tenant arrives
- [x] 2.3 Implement `emit_marker` (a `move_markers` row and `pg_logical_emit_message` in one transaction) and `applied_through` with replication origin progress, and `disable`/`enable` (L8); verify the marker is reported applied only after every earlier change of the tenant is visible on the destination
- [x] 2.4 Implement teardown per side and the prerequisites probe with `rustdrive admin shard check-replication` (L11, L13); verify teardown from either side with the other stopped, then from the other, leaves no publication, subscription, main slot or sync slot, and the probe names each missing prerequisite

## 3. Online move steps

- [x] 3.1 Add the online branch of the move machine (`preparing`, `syncing`, `catching_up`, `quiescing`, `fencing`, `draining`, `final_sync`, `verifying`, `cutting_over`, `post_verifying`), each step idempotent under its lease (L7); verify a mover killed in each online step is resumed by another node and finishes
- [x] 3.2 Implement the fence gate: lag thresholds over stable samples, claims paused until no job of the tenant runs, the short fence lock timeout and its retries (L16); verify lag above the threshold never fences, a long job delays the fence without failing writes, and a lock timeout retries without fencing
- [x] 3.3 Implement the fence budget: unfence and re-enable the subscription when `max_fence_seconds` would be crossed, retry, abort after `max_fence_attempts` (L16); verify each outcome and that writes are accepted on the source after an unfence
- [x] 3.4 Implement abort for every online step before `cutting_over` (teardown first, then the phase-8 destination purge and unfence) (L11); verify the source is `active`, the destination holds no row of the tenant and neither shard holds a replication object
- [x] 3.5 Add `--mode auto|online|fenced` and `--verify incremental|full` to `rustdrive admin tenant move`, the `auto` fallback and the concurrency limits (L13, L14); verify `auto` runs a fenced move when `wal_level = replica`, `online` refuses naming it, an over-budget fenced fallback is refused, and a second online move from the same source waits
- [x] 3.6 Prove continuity in online mode: phase 8's cursor-continuity test (change cursor, SSE `Last-Event-ID`, webhook subscription) passes across an online move of a writing tenant; document the modes in `docs/ops/sharding/moves.md`

## 4. Verification

- [x] 4.1 Implement pass 1 (chunked full checksum before the fence with LSN-ordered reads and retries, `verified_seq`) (L15); verify it converges while the tenant writes and catches a missing table and a wrong filter
- [x] 4.2 Implement pass 2 under the fence (row counts, applied keys, audit chain tail and heads, `moved_in` above `verified_seq`, replication health) and the automatic or explicit full mode (L15); verify a row altered on the destination fails naming the table, an event with `moved_in = false` fails, and a small tenant gets the full checksum
- [x] 4.3 Implement pass 3 after cut-over on the destination snapshot exported at cut-over, the mismatch alert and the held source retention, and document verification across online moves in `docs/audit.md` (L15); verify a change suppressed on the destination passes pass 2, fails pass 3, records the table and keeps the source rows past retention

## 5. Safety

- [x] 5.1 Refuse `rustdrive migrate` on a shard taking part in an online move, under the schema lock, and add `--abort-online-moves` (L9); verify the refusal names the move, a move's `preparing` waits for a running migration, and the abort option aborts, tears down and then migrates
- [x] 5.2 Implement `moves.replication_janitor` per shard (L11); verify it drops every kind of object a killed move leaves, keeps a running move's, drops objects of a move unknown to a restored catalog after an hour, and reports `rustdrive_tenant_move_orphaned_objects`
- [x] 5.3 Make the departed purge refuse a tenant with a `move_replication` row on the shard, and pause job claims with `claims_paused_at` (L11, L16); verify the purge waits until the source side is torn down, and a queued job of a paused tenant runs on the destination after cut-over exactly once
- [x] 5.4 Write the runbooks in `docs/ops/sharding/online-moves.md`: prerequisites checklist, lag, retained WAL, orphaned objects, pass-3 mismatch, aborting before an upgrade

## 6. Observability

- [x] 6.1 Add the online-moves dashboard and the L18 alerts; verify `promtool test rules` for each alert, `check_dashboards.py` and the contract check
- [x] 6.2 Extend the scrape test to a running online move; verify every L18 series is present with `shard` and none has a tenant label

## 7. Contract of phase 8's expand step

- [x] 7.1 Drop the legacy shard `rate_limits` and `ipfs_worker_heartbeats` (migrations 1210–1214) and their manifest entries, in the release after the one that reads them only from the catalog (phase-8 open question 8); verify the phase-2 rate-limit tests, the phase-6 sidecar readiness test and the manifest test, and that `rustdrive migrate` refuses the drop while an online move runs

## 8. Deployment and scale tests

- [x] 8.1 Add `replicationUrlSecret` and `moveAdminUrlSecret` per shard to the Helm chart, mounted as `*_FILE` on worker pods only (L12); verify helm-unittest and that no ConfigMap holds a connection string
- [x] 8.2 Run both kind shard servers with `wal_level = logical`, `rustdrive_replication`, TLS from the test issuer and a NetworkPolicy between them, and document the prerequisites in `docs/ops/helm.md` and `docs/ops/scaling.md` (L19); verify `kind_up.sh` and `check-replication s0 s1` in the smoke test
- [ ] 8.3 Add the online-move-under-load, subscriber-kill, slot-over-limit and mover-kill scenarios to `scale.yml` (L20) and the phase-9 section of `docs/ops/chaos.md`; verify one green nightly run with kind thresholds and zero replication objects left after each scenario
- [ ] 8.4 Keep the online fence from starving under load (found by 8.3): on kind under the mixed scenario most fence attempts did not get the tenant's gate lock in their 3 waits of 500 ms (8 of 9 in one run, all 10 in another, all 20 in a third, which aborted the move), because the tenant's write transactions hold the gate for seconds (a trash purge's batch took ~4 s), so with the default `move.online.max_fence_attempts` (3) the move aborts. Bound the gate holders (for example shorter purge and batch transactions) or let the fence queue ahead of new gate takers; verify `online_move_under_load.sh`'s `lock_failures_within_budget` (at most 2 lock failures) in the nightly
- [ ] 8.5 Bound the gated transactions of large deletes (L16, known long holders): `empty_trash` (every trash root in one transaction), `delete_node` and the trash purge (one subtree per transaction) grow with the data. Split them (one trash root per transaction, a subtree in batches) with an audited outcome per committed part and no partial restore; verify an adapter test that a fence attempt gets the gate lock while a large trash is purged or emptied

## 9. Exit gate

- [ ] 9.1 Run the isolation check on two shards in CI: a moved tenant's destination holds no row of any other tenant, and the publication matches the manifest
- [ ] 9.2 Run the chaos scenarios in CI: subscriber killed mid-sync, a slot over its limit, the mover killed in each online step; verify each move finishes or aborts with zero replication objects on either shard and `audit verify` passing for every tenant
- [ ] 9.3 On the reference cluster, run 20 online moves under the mixed load; verify fence p99 < 2 s and max < 5 s (`rustdrive_tenant_fenced_seconds{mode="online"}` and the client ledger), no lost upload, no repeated webhook delivery, cursor continuity, `audit verify` for every tenant, every pass 3 clean, and p99 listing < 150 ms on both shards outside the fence
- [ ] 9.4 With `wal_level = replica` on a source, verify `--mode auto` completes a fenced move and `--mode online` refuses naming the prerequisite
- [ ] 9.5 Run `openspec validate --all --strict`, `cargo clippy -D warnings` and the full test suite; verify they are green
- [ ] 9.6 Mark phase 9 in `ROADMAP.md` with links to the reference-run reports
