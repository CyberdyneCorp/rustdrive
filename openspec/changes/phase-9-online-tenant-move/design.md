# Design

## Context

Phase 8 places each tenant on one PostgreSQL shard and moves a tenant between shards with a fenced move ([phase-8 design](../phase-8-tenant-sharding/design.md), decisions T16–T18): fence the source (reads proceed, writes get 503 `tenant_moving`), drain jobs, the audit chain, the outbox and webhook dispatch, `COPY` every table of the manifest, verify row counts, checksums and the audit chain, cut over (destination `active`, catalog epoch + 1, source `departed`), then purge the source after a retention. The fence covers the whole copy and verification and is bounded by `move.max_fenced_seconds` (300 s).

Phase 8 already sketched the online variant (its design's "Online move" section, streams.md row W2-MOVE-ONLINE and section 4). Phase 9 fixes the details that sketch left open: how the initial sync is done, what happens to tables without `tenant_id`, sequences, triggers and `TRUNCATE`; how the fence stays within seconds when the drain and the verification are proportional to the tenant; how replication objects are cleaned up on every failure; and what operators must provide.

Everything below builds on phase-8 decisions and does not change them: the residency gate (T5) and its states and epochs, events keyed `(tenant_id, seq)` with numbers preserved and `moved_in` (T9), the manifest (T17), the move state machine and its leases (T16), the departed purge (T18), the metrics without a tenant label (T22).

### PostgreSQL facts this design relies on

PostgreSQL 17 is pinned in compose and kind; online moves need ≥ 16 (L13). Sources: PostgreSQL 18 and 19 documentation, chapter 29 (Logical Replication), `CREATE PUBLICATION`, `CREATE SUBSCRIPTION`, and section 19.6 (replication settings).

| Fact | Consequence here |
| --- | --- |
| Row filters (`FOR TABLE t WHERE (…)`, ≥ 15) are evaluated before publishing; the initial copy also applies them when the subscriber is ≥ 15. With `UPDATE`/`DELETE` published, the filter may reference only replica-identity columns ([29.4](https://www.postgresql.org/docs/18/logical-replication-row-filter.html)) | `tenant_id` is in the primary key (the default replica identity) of every tenant table since T9 but two keyed by a globally unique value, `access_keys` (`key_id`) and `confirmation_tokens` (`token_hash`): migration 1206 gives those a unique index on `(tenant_id, <key>)` as replica identity (`USING INDEX`), so `WHERE (tenant_id = '<uuid>')` is valid on every published table; `tenants` filters on `id`. Without it, every `UPDATE`/`DELETE` of those tables on the source fails while a publication exists, for every tenant |
| Row filters allow only simple expressions: no user-defined functions, no non-immutable functions, no system columns | The filter is a literal UUID comparison, generated per move |
| An `UPDATE` whose old row matches and new row does not becomes a `DELETE` (and vice versa an `INSERT`) | `tenant_id` never changes, so this never happens; a test asserts no tenant table updates `tenant_id` |
| **Row filters have no effect on `TRUNCATE`** (29.4.1); a replicated `TRUNCATE` empties the whole table on the subscriber | Publications are created with `publish = 'insert, update, delete'`; a `TRUNCATE` on the source would otherwise erase every tenant's rows of that table on the destination (L3) |
| `FOR ALL TABLES` and `FOR TABLES IN SCHEMA` do not allow row filters | Each publication lists the manifest's tables explicitly (L2) |
| DDL is not replicated; data that does not fit the subscriber's schema makes the apply worker error until the schema is fixed ([29.9](https://www.postgresql.org/docs/19/logical-replication-restrictions.html)) | No migration runs on a shard taking part in an online move (L9) |
| Sequences are not replicated in 17 and 18; 19 adds `ALTER SUBSCRIPTION … REFRESH SEQUENCES`, which requires a 19 publisher | Sequences and identities are advanced at cut-over by phase 8's `advance_sequences` (L6) |
| Large objects are not replicated | Rustdrive has none (blobs live in RustFS; no `oid` or `lo_*` column in any migration); the manifest test refuses a `lo`/`oid` column (L5) |
| The apply worker and table-sync workers run with `session_replication_role = replica`: ordinary triggers, including the internal foreign-key triggers, do not fire; triggers marked `ENABLE REPLICA` or `ENABLE ALWAYS` do | No audit enqueue, refcount or residency trigger fires on the destination, and rows arrive verbatim (like phase 8's import guard); two replica-only triggers are added on purpose (L4, L8) |
| Each table is first copied by a table-sync worker with its own snapshot and slot, then caught up to the apply worker; the table is consistent once its state in `pg_subscription_rel` is `r` (ready) | The move waits for every table to be `r` before it can fence (L7) |
| A subscription creates its slot on the publisher; `DROP SUBSCRIPTION` contacts the publisher to drop it and fails if it cannot, unless the slot is first detached with `ALTER SUBSCRIPTION … SET (slot_name = NONE)`, which then leaves the slot to be dropped by hand; table-sync slots are named `pg_<suboid>_sync_<relid>_<sysid>`, and those of unfinished tables are left on the publisher only when it is unreachable during `DROP SUBSCRIPTION` | Teardown detaches, then drops the slots on the source itself, so it works with either side down (L11) |
| `max_slot_wal_keep_size` caps the WAL a slot may retain; past it the slot is invalidated (`wal_status = lost`, `invalidation_reason` in ≥ 17). 18 adds `idle_replication_slot_timeout`, which invalidates idle slots at a checkpoint | An online move requires a bounded `max_slot_wal_keep_size`, aborts at half of it, and recommends `idle_replication_slot_timeout` on 18 as a last backstop (L10) |
| `disable_on_error` (≥ 15) disables a subscription on an apply or table-sync worker error; `pg_stat_subscription_stats` counts apply and sync errors (≥ 15) and, from 18, conflicts by type. A table-sync worker that finds its table in `data` drops its old table-sync slot before copying again; one in `init` creates it and fails when it exists | Any apply error or conflict aborts the move (L7); a table sync stopped by a worker error is restarted a bounded number of times (L10) |
| `origin = none` (≥ 16) does not forward changes that an apply worker wrote; `binary = true` copies the initial data in binary (≥ 16); `streaming = parallel` (≥ 16, default in 18) applies large in-progress transactions; `failover = true` (≥ 17) keeps the slot across a publisher failover when standbys sync slots | Subscriptions are created with `origin = none, binary = true, streaming = parallel, disable_on_error = true`, and `failover = true` when the source has slot-syncing standbys (L2, L10) |
| `CREATE SUBSCRIPTION` needs `pg_create_subscription` (≥ 16) and `CREATE` on the database; by default (`run_as_owner = false`, ≥ 16) changes are applied as each table's owner, so the subscription owner must be able to `SET ROLE` to it. The connection role needs `REPLICATION` and `SELECT` on the published tables for the initial copy; `pg_hba.conf` matches logical connections by database name | The destination's subscription is owned by the schema-owner role through a mover-only connection; the source's replication role has `REPLICATION` and `SELECT` on the manifest tables only (L12) |
| Logical decoding needs `wal_level = logical` (a restart) and slots and senders (`max_replication_slots`, `max_wal_senders`); the subscriber needs `max_logical_replication_workers`, `max_sync_workers_per_subscription`, `max_worker_processes`. The walsender decodes all of the source's WAL and filters it | `wal_level = logical` is a standing setting on every shard; at most one online move per source shard by default, because each one decodes the whole source WAL (L14) |
| `pg_logical_emit_message(true, prefix, content)` writes a transactional WAL record and returns its LSN; the subscriber's replication origin progress (`pg_replication_origin_progress('pg_<suboid>', true)`) is the source LSN of the last flushed applied commit. A subscription never requests messages from `pgoutput`, so a transaction holding only the message is skipped as empty and origin progress never reaches its LSN; committed with a change to a published table, it is reached (checked by E-LOGICAL-FACTS on PostgreSQL 18) | The final catch-up commits the marker with a `move_markers` row and waits for its LSN, measured on the destination (L8) |

## Goals / Non-Goals

**Goals:**
- Move a tenant while it keeps reading and writing, with a write outage (the fence) whose p99 is under 2 s on the reference cluster.
- Keep every phase-8 invariant: the gate refuses the destination until cut-over, no lost or repeated write, event or webhook delivery, cursor continuity, audit chain and anchors unchanged, verification before cut-over, abort before cut-over always returns to the source, RustFS untouched.
- Never leave a publication, subscription or slot behind on either shard, and never let a move fill a shard's disk.
- Fall back to the fenced move where the prerequisites are missing.

**Non-Goals:** see [proposal.md](proposal.md).

## Decisions

The decision IDs L1–L22 are defined in [streams.md](streams.md) section 0.2; this section explains how they fit together.

### Initial sync: a row-filtered publication and a native subscription (L1, L2)

Two ways to get the rows across were considered:

| | **Native subscription (chosen)** | Mover-driven copy and slot |
| --- | --- | --- |
| How | `CREATE PUBLICATION rd_move_<id> FOR TABLE <every copy table> WHERE (tenant_id = '<X>') … WITH (publish = 'insert, update, delete')` on the source; `CREATE SUBSCRIPTION rd_move_<id> … WITH (copy_data = true, …)` on the destination. PostgreSQL's table-sync workers copy each table's filtered rows, then the apply worker streams changes | The mover creates a logical slot with an exported snapshot, runs phase 8's binary `COPY` of every table under that snapshot, then decodes `pgoutput` from the slot itself and applies the changes on the destination |
| Snapshot | One per table; consistent across tables once every table is `r` and the apply worker passes the fence marker | One consistent snapshot for all tables |
| Code we write | Publication and subscription management, progress probes, teardown (a few hundred lines of SQL) | A `pgoutput` decoder, type handling for every column type, an apply loop with ordering, transactions, `TOAST` "unchanged" values, restart positions and feedback (the part PostgreSQL already tests) |
| Survives a mover crash | Yes: replication runs inside PostgreSQL; the next mover only observes | No: streaming stops with the mover; resuming needs our own feedback bookkeeping |
| Network | The destination server must reach the source server | Only the mover reaches both |
| Throughput | Parallel table sync (`max_sync_workers_per_subscription`), binary copy, parallel apply | Bound by one mover process |

The native subscription reuses PostgreSQL's tested copy, decoding and apply, and keeps streaming while movers fail over, which matters for a step that runs for hours. Its cost is the shard-to-shard network path, already listed as a phase-9 prerequisite in phase 8 (streams.md section 4). The mover-driven variant is kept as a backlog option for deployments that cannot open that path (open question 1).

The publication's table list and filters are generated from the phase-8 manifest (T17), not written by hand:

| Manifest rule | Online handling |
| --- | --- |
| `copy`, `copy_events`, `copy_audit`, `copy_identity` | Published with `WHERE (tenant_id = '<X>')`; `tenants` with `WHERE (id = '<X>')`; `move_markers` (not in the manifest) with `WHERE (tenant_id = '<X>')`, only for the final-position marker (L8) |
| `drain` (`relationship_outbox`, `audit_pending`) | Not published. They keep moving on the source while the tenant writes; the phase-8 drain empties them under the fence, as before |
| `skip` (`blob_orphan_sightings`) | Not published (shard-local evidence) |
| `none` (`webhook_dispatch_state`, `schema_meta`, `tenant_residency`) | Not published: no `tenant_id`, or per-shard state. The legacy `rate_limits` and `ipfs_worker_heartbeats` are no longer shard tables: migration 1210 drops them (L21), and they leave the manifest |

Before creating the subscription, the mover reads `pg_publication_tables` (table set and `rowfilter`) and `pg_publication` (`pubtruncate = false`, `puballtables = false`) back and refuses unless they equal what the manifest generated. The manifest test of phase 8 gains the online checks (L5): every published table has a replica identity containing `tenant_id` (`id` in `tenants`): `default` with such a primary key, or `USING INDEX` on a unique index holding it (1206), is a plain logged table, has no stored generated column, no `oid`/`lo` column, and carries the replica-only tracking trigger (L8).

### Triggers, events and sequences on the destination (L4, L6)

The apply and table-sync workers run with `session_replication_role = replica`, so the destination's ordinary triggers stay silent while rows arrive: the audit enqueue trigger (0101), the blob refcount trigger (1000), the residency trigger on `tenants` (1105) and foreign-key checks. That is what phase 8 achieved with `rustdrive.tenant_import = on`: rows arrive verbatim, refcounts and derived rows included, because every tenant table is published.

One difference: phase 8's `copy_events` sets `moved_in = true` while copying. Replicated events arrive as the source wrote them, `moved_in = false`, and after cut-over the destination's dispatcher would deliver them again. A `BEFORE INSERT OR UPDATE` trigger on `events`, marked `ENABLE REPLICA` (so it fires only in replication workers, never for the API), sets `NEW.moved_in = true` (migration 1201). Verification asserts it (L8), and the phase-8 checksum already excludes `moved_in`.

Sequences are advanced at cut-over exactly as phase 8 does (`advance_sequences`: `events_seq_seq` to at least the source's, `credit_ledger`'s identity past its highest copied ID), under the fence, in milliseconds. PostgreSQL 19's sequence synchronization is not used: it needs 19 on the publisher and covers nothing `advance_sequences` does not.

### The online step sequence (L7)

The online mode adds steps to phase 8's machine and keeps every phase-8 step it shares. Catalog migration 1240 extends `tenant_moves.step` and adds `replication jsonb` (names, subscription OID, marker LSN, sync states) and `fence_attempts`.

| Step | Action | Failure handling |
| --- | --- | --- |
| `planned` | Phase-8 checks, plus the prerequisites probe on both shards (L13), concurrency limits (L14), and a WAL estimate: source WAL rate × estimated sync time must stay under half of `max_slot_wal_keep_size` (`--force` skips the estimate and relies on the sampled retained-WAL abort of `syncing`; an unmeasured rate is treated the same way) | Prerequisites missing: `--mode auto` continues as a fenced move when its estimate fits the fenced budget, otherwise refuses; `--mode online` refuses naming each missing item |
| `preparing` | Destination residency `importing` at epoch + 1 (phase 8); destination holds no row of the tenant; marker rows in `move_replication` on both shards (L9) under the schema lock; publication on the source; read back and compare; subscription on the destination | Abort: teardown (L11), delete the residency row |
| `syncing` | Wait until every table is `r` in `pg_subscription_rel`. The tenant is `active` on the source and writes normally | Apply error, slot `lost`, retained WAL over the limit, `move.online.max_sync_hours` exceeded: abort. A table sync stopped by a worker error: restarted (L10), abort after 5 restarts |
| `catching_up` | Pre-fence verification (L15 pass 1) and wait until lag ≤ `fence_max_lag_bytes` and ≤ `fence_max_lag_ms` for `fence_stable_samples` consecutive samples (1 s apart) | As `syncing` |
| `quiescing` | Pause job claims for the tenant (`tenant_residency.claims_paused_at`, 1203) and wait until it has no `running` job; reads, writes and enqueues continue | Running jobs past `move.drain_timeout_seconds`: resume claims, back to `catching_up` once, then abort |
| `fencing` | Phase-8 fence with `move.online.fence_lock_timeout_ms` (500) instead of 10 s; records `fenced_at` | Lock timeout: retry up to 3 times without fencing, then back to `catching_up` |
| `draining` | Phase-8 drain (no running job, empty `audit_pending`, no pending outbox entry, dispatcher past the last `seq`): with claims already paused this is the audit writer's and dispatcher's next tick | Fence budget exceeded: unfence (L16) |
| `final_sync` | In one source transaction, insert the move's `move_markers` row and `pg_logical_emit_message(true, 'rustdrive.move', '<id>')`; wait until the destination's origin progress reaches that LSN; disable the subscription, so nothing more is applied | Fence budget exceeded: unfence (L16), which re-enables the subscription |
| `verifying` | Incremental verification under the fence (L15 pass 2) | Mismatch: abort with the report; fence budget exceeded: unfence (L16) |
| `cutting_over` | The destination side of the teardown first (L11: subscription detached and dropped, so no apply can follow), then phase 8 unchanged: sequences advanced, destination `active`, audited `tenant.moved`, catalog `shard = to`, epoch + 1, `NOTIFY`, source `departed`, claims pause cleared. Just before the destination becomes `active`, the mover opens a `REPEATABLE READ` transaction there and exports its snapshot for pass 3 | Idempotent; no abort from here (phase 8) |
| `post_verifying` | Teardown of the source's publication and slots first, then the full phase-8 checksum of the destination snapshot against the frozen (departed) source (L15 pass 3), bounded by `move.online.post_verify_timeout_seconds` | Mismatch: alert, `tenant_moves.verification` records it, the source rows are held past the retention until an operator releases them (`move-release-source`); timeout or lost snapshot: `incomplete` |
| `cleanup_pending`, `done` | Phase 8 unchanged; the departed purge additionally refuses while a `move_replication` row for the tenant exists on that shard (L11) | — |

`rustdrive admin tenant move-abort` works until `cutting_over`, as in phase 8. Every step before the fence leaves the tenant writable; the fence is the only window in which writes fail, and it opens only when everything slow has already happened.

### The fence budget and the write-unavailability SLO (L16)

The fence covers: the exclusive gate lock (it waits for in-flight transactions of the tenant and queues new ones behind it, so its timeout is short), the drain (fast because claims were paused before), the final catch-up (bounded by the lag threshold), the incremental verification (bounded by the rows changed since pass 1) and cut-over. `move.online.max_fence_seconds` (default 5) is a hard cap: if `draining`, `final_sync` or `verifying` would cross it, the mover unfences the source (residency back to `active`, catalog `active`), keeps the subscription running, and returns to `catching_up`; after `move.online.max_fence_attempts` (3) it aborts. Every call made under the fence runs within what is left of the cap (it is cancelled, and the source unfenced, when the cap runs out), so no single drain check, copy or checksum can overrun it. A fence lock not granted in its `fence_lock_attempts` waits also uses up a fence attempt: the move returns to `catching_up` unfenced, and the last allowed one aborts it (counted as `result="aborted"`). Unfencing before cut-over is always safe, because the source is still the owner.

**What holds the gate (task 8.4).** The exclusive lock waits only for the tenant's transactions already in flight: PostgreSQL queues new shared requests behind a waiting exclusive one. Its wait is therefore bounded by the longest gated transaction, and the fence must never wait for slow work. On kind under the mixed load, sampling `pg_locks` every 100 ms during the move found only simple uploads holding the gate for long. Each upload held its transaction for up to 3.7 s, mostly idle in transaction, while it ran three blob-store calls inside it:

1. it encrypted and staged the body (an S3 PUT);
2. it copied the staged body to its blob key (a COPY);
3. it checked the copy under the object-key lock (a HEAD).

The next upload into the same folder waited on the folder's row lock behind it. With 3 upload clients the gate was never free for one 500 ms wait, so 8 to 20 attempts in a row failed.

We bound the holders rather than the wait: **no transaction holds the gate across staging or copying a blob.** A simple upload now runs like a resumable or file-request upload:

1. A short transaction checks the target and looks up the content's locator, so a refused upload stores nothing.
2. With no transaction open, the content is encrypted, staged and copied to the upload's own blob key (`t/{tenant}/u{token}`, as resumable uploads name theirs), unless a blob of the tenant already holds it.
3. A second short transaction checks the target again, inserts the blob (or takes the one a concurrent upload of the same content inserted), keeps the object under the object-key lock (one HEAD) and records the version. That HEAD is the only blob-store call under the gate; if a sweep deleted the copy meanwhile (rare), the copy is made again from staging there.

A copy the commit did not use is deleted after it. One left by a crash is an orphan that blob reconcile deletes after the grace period. If the content's blob was collected, or the folder became confidential between the two transactions, the content is staged again once. Older blobs keep their keyed object names. The regression tests take the fence's lock during every blob-store write of an upload against PostgreSQL (`tenant_uow.rs`) and check that no fake transaction is open then (`upload/tests/failures.rs`).

Rejected:
- **A longer `lock_timeout` or more waits.** These lengthen every fenced write's wait and would not bound a holder; the fence SLO and `max_fence_seconds` stay as they are.
- **Letting the fence queue ahead of new gate takers.** It already does.

**Large deletes run in parts (task 8.5).** Three gated transactions used to grow with the data they deleted: `empty_trash` removed every trash root of a drive in one transaction, `delete_node` a subtree of any size, and the trash purge (`TrashPurge::purge_one`) one expired trash root with its whole subtree (a purge batch of about 4 s was seen once on kind). A large delete during a fence cost that fence attempt. They are now bounded (`usecases/tree/parts.rs`):

1. **One item, then one part, per transaction.** `empty_trash` deletes one trash root at a time, after reading the list in a short transaction of its own; an item restored meanwhile is skipped. Each part deletes at most `Settings::delete_part_nodes` (500) nodes of the item's subtree (`TreeRepo::next_delete_part`, locked, then `delete_nodes` in one statement): nodes without a child while more than 500 are left, then the rest, deepest first. Every committed state is a consistent tree: no child without its parent, the deleted versions' blob references released, their `parent` relationships deleted through the outbox. The first part moves the items trashed on their own inside it to the drive root (A13); later parts skip that read, since nothing inside a trashed item can be trashed on its own. A part neither sorts nor rereads the subtree: its reads stop after about 500 rows, each leaf checked with one index probe; what still grows with the subtree is the bitmap of its `nodes_path` entries, about 12 ms per 200,000 nodes on a laptop (30 ms with 150,000 deleted rows not yet vacuumed), so a part stays far below the fence's 500 ms wait up to millions of nodes. Against a local PostgreSQL, purging the regression test's 5,000-node trash in one transaction refused two 300 ms fence waits in a row; in parts of 500 every wait was granted.
2. **An audited outcome per committed part.** Each part appends its own `file.deleted` naming the item, with the nodes it removed and `partial: true` until the part that deletes the item; the change feed's rule of one event per transaction holds. A delete of at most 500 nodes is one part with exactly the event it had before. Emptying the trash adds a `file.deleted` per item (`reason: trash_emptied`) and ends with the `trash.emptied` summary in a transaction of its own. HTTP statuses do not change.
3. **No partial restore: a partly deleted item cannot be restored.** The first part that does not finish its top marks it `nodes.purging` (migrations 1290 and 1291, the latter the partial index built concurrently) in its own transaction, trashing it first if it was live (a permanent delete of a live folder; the top is touched, a new revision, as `trash_node` does). Only a trashed node can be marked. Restoring a trash item that is purging, or that holds a purging node trashed with it, answers 409 `conflict`. That second case is a node trashed with its folder and then deleted on its own: it stays where it is, inside the folder's trash item, and the folder can be restored once the node's delete has finished (the delete locks the folder in its first part, so a concurrent restore waits for it and then sees the mark). We chose refusal over restoring what remains: a user who asked for a delete never gets a half-deleted tree back, and the marker is one boolean the purge also uses.
4. **Resumption.** If a delete stops between two parts (a crash, a lost connection, the singleton lock lost), its top stays in the trash, marked purging. The `trash.purge` singleton lists purging nodes first, whatever their age and whether or not they are trash roots of their own (an index walk of `nodes_purging`), then the oldest expired trash roots (an index walk of `nodes_trash_expiry`), and finishes them (`reason: delete_resumed` when the item had not expired); deleting it again or emptying the trash also continues it. The purge checks its lock between parts.

**Holders this task leaves.** A permanent delete of a *live* folder larger than one part first moves what is left of it to the trash, in its first part: one `UPDATE` over the subtree, as long as `trash_node` on that folder. That, `trash_node`, `restore_node` and moving a large folder (one statement over the subtree each) still grow with the subtree; nothing bounds them yet. They write one row per node and no blob or relationship, so they are much shorter than the deletes were, but a fence that meets one on a very large folder can lose that attempt.

The regression tests take the fence's lock (exclusive, 300 ms `lock_timeout`) over and over while a 5,000-node trash is purged and while it is emptied, and require every attempt to be granted, one of them with the trash half deleted (`tenant_uow.rs`); the application tests stop a delete, an empty-trash and a purge after each part and check the tree, the reference counts and the relationship deletes, then finish them (`usecases/tree/{delete,purge}.rs`).

`online_move_under_load.sh` keeps `lock_failures_within_budget` (at most 2 lock failures), so a new long holder fails the nightly.

The cap holds while the mover holding the move is alive. If that process dies under the fence, nothing unfences until another node claims the move after its lease expires (`move.lease`, 60 s by default). The successor keeps the recorded `fenced_at`, so the time already fenced counts against the cap, and on resume it unfences at once when the cap has passed. The worst case after a mover crash is therefore `max_fence_seconds + lease` (65 s with the defaults), counted in `rustdrive_tenant_fenced_seconds`. We keep the lease uniform rather than shortening it under the fence: a shorter lease while fenced would trade this rare bound for lease churn on every fence, and the fence SLO (p99 < 2 s) is measured with live movers.

Before the fence (`syncing`, `catching_up`), a shard that cannot be reached does not abort the move at once: the move is deferred and checked again, and aborts once its replication has run longer than `move.online.max_sync_hours`, the time the move allows (the tenant writes on its source meanwhile). An abort tears down each side as soon as that shard is reachable, so a reachable source drops its publication and slots, and stops retaining WAL, while the destination is down; the destination is purged only after its own teardown.

The SLO is measured, not assumed: `rustdrive_tenant_fenced_seconds{mode="online"}` (buckets from 0.1 s) on the mover, and in the load test the longest window in which the moved tenant's writes got `tenant_moving`, from the client ledger. Target on the reference cluster: p99 < 2 s over 20 online moves under the mixed scenario, no fence over 5 s (exit gate 9.3).

### Verification in three passes (L15)

Phase 8 verifies under the fence because the data is static there; doing that for an online move would make the fence proportional to the tenant. The checksum itself is reused from phase 8 (W2-MOVE-COPY's per-table count and order-independent checksum over the manifest's column list, `moved_in` excluded):

1. **Pass 1, before the fence** (`catching_up`): the phase-8 checksum per table in key-range chunks (`move.online.verify_chunk_rows`, 10 000) on both shards, each destination chunk read after the destination's origin progress passed the source LSN read before the source chunk. Chunks with concurrent writes may differ; they are retried until they match or the fence. Pass 1 catches structural errors (a missing table, a wrong filter, a type mismatch) while nothing is at stake, and records the highest event `seq` it saw (`verified_seq`).
2. **Pass 2, under the fence** (`verifying`): row counts per table; the rows recorded in `move_applied_keys` since pass 1 (a replica-only trigger on every published table logs `(table, primary key)` of each applied change while the move is tracking, 1202), compared row by row with the source; the audit chain's heads equal on both shards and its tail after pass 1's head equal to the source's row by row (every column, the hashes included; under the replica role the destination's link triggers do not fire, so the chain's hashes are re-verified by `audit verify` after the move, not by the mover); every event `moved_in` above `verified_seq`, or above the lowest event in `move_applied_keys` when that is lower (event numbers come from a sequence, so an event numbered at or below `verified_seq` can commit after pass 1 checked its range; it is applied after tracking started and therefore logged); the replication health invariants (every table `r`, no apply or sync error, no conflict where counted, publication unchanged). Its cost is proportional to the changes since pass 1, not the tenant. Note what it cannot see: a source change that never reached the destination. With `tenant_id` immutable, no `TRUNCATE` published, DDL locked out and apply errors aborting, that cannot happen without one of those invariants failing, and pass 3 checks it anyway.
3. **Pass 3, after cut-over** (`post_verifying`): the full phase-8 checksum of every table, on the destination snapshot exported at cut-over (before any new write) against the source, which is `departed` and therefore unchanged. Exact, and off the fence. A mismatch cannot undo the cut-over, so it raises an alert, records the table, and keeps the source rows past their retention for repair. Pass 3 is bounded by `move.online.post_verify_timeout_seconds` (3600) counted from just before the export, and records `incomplete` on timeout or when the process holding the snapshot stopped. While the source rows are held (`verification.post_verify.source_held`), the move stays in `cleanup_pending`, `tenants.departed_purge` skips the tenant on the source and a new move of the tenant is refused (409 naming `move-release-source`); `rustdrive admin tenant move-release-source --org <org>` (after repairing the destination) records who released them, and the move then finishes and the purge runs after the retention. Each outcome is counted in `rustdrive_tenant_move_post_verify_total{result}` (L18). A move in `post_verifying` no longer counts against `max_per_source_shard` or `max_per_destination_shard`: its source side is dropped first, so pass 3 decodes no WAL.

`--verify full` keeps phase 8's behaviour (full checksum under the fence); the mover picks it automatically when its estimate is under 1 s, so small tenants get the exact check before cut-over. Because the fence never outlasts `move.online.max_fence_seconds`, an explicit `--verify full` is refused (409) when the tenant's fenced estimate exceeds it, and `--verify incremental` is refused for a move that runs (or with `auto` falls back to) fenced. Open question 3 asks whether pass 3 after cut-over is acceptable as the default for larger tenants.

### Isolation and conflicts (L3, L17)

The destination accepts no tenant write before cut-over: its residency is `importing`, the gate raises `RD001` for every request, and shard-bound workers skip non-`active` tenants (phase 8 W2-RESIDENCY). The only writer of the tenant's rows on the destination is the apply worker. A conflict (a row already present) can only mean the destination held rows of the tenant, which `preparing` forbids; with `disable_on_error` the subscription stops and the move aborts. Other tenants' rows cannot be replicated: the publication lists only the manifest's tables with the tenant's filter, `TRUNCATE` is not published, and the mover verifies the publication's definition before subscribing. The isolation test (L20) seeds two tenants on the source and one on the destination and checks, after the move, that the destination holds no row of the tenant that stayed.

### No orphaned replication objects (L9, L10, L11)

Names are derived from the move ID (`rd_move_<32 hex>`), for the publication, the subscription and its slot. Each shard records what it holds in `move_replication (move_id, tenant_id, role source|destination, subscription_oid, created_at)` (1200), so a shard knows its replication objects without the catalog.

Teardown is idempotent and works with either shard down: on the destination, `ALTER SUBSCRIPTION … DISABLE`, `SET (slot_name = NONE)`, `DROP SUBSCRIPTION IF EXISTS`, then purge `move_applied_keys` of the move; on the source, terminate the walsender holding the move's slots if any, `pg_drop_replication_slot` for the main slot and every `pg_<suboid>_sync_%` slot, `DROP PUBLICATION IF EXISTS`; each side then deletes its `move_replication` row. Each part is retried until it succeeds. Abort runs teardown before purging the destination rows, so no apply can re-insert them.

`moves.replication_janitor`, a per-shard singleton (every 10 min), drops every `rd_move_%` publication, subscription or slot, and every `pg_%_sync_%` slot of a subscription it recorded, whose move is finished, aborted or unknown to the catalog for over an hour, and reports what it found in `rustdrive_tenant_move_orphaned_objects`. Dropping replication objects of a move that has not cut over is always safe: the move aborts and the source still owns the tenant. After cut-over, the subscription is already gone (`cutting_over` drops it first) and only the source's publication and slots remain until `post_verifying` drops them, so the janitor may drop those too. On PostgreSQL 18, `idle_replication_slot_timeout` (recommended 1 day) is the last backstop for a slot nobody uses.

Transient table-sync errors (task 8.4, found by the subscriber-kill chaos scenario). With `synchronous_commit = off`, a subscriber crash mid-sync could lose a table-sync worker's last state change. The slot work on the source that came with that change is durable, so the two disagree after the crash. Two cases were seen:

- **The `data` state is lost after the worker created its slot.** The next worker finds its table in `init` and fails creating the slot (`replication slot "pg_<suboid>_sync_<relid>_<sysid>" already exists`; `<sysid>` is the subscriber's system identifier). PostgreSQL would retry, but `disable_on_error` disables the subscription at the first error, and counting that error as a failure aborted every such move.
- **The `syncdone` state is lost after the worker dropped its slot.** The next worker finds its table in `finishedcopy` and fails at every start (`could not start WAL streaming: replication slot … does not exist`). This error comes before the worker's error handling, so it neither disables the subscription nor counts as a sync error. The sync would wait silently until `move.online.max_sync_hours`.

Decisions:

1. **Make the state changes durable.** The subscription uses `synchronous_commit = local`, so each state change reaches the destination's disk before the worker's next step. In the first case a restarted worker then finds `data` and drops its old slot itself. This makes the second case rare, not impossible: PostgreSQL's table-sync worker writes `syncdone`, drops its slot on the source, and only then commits locally, so a subscriber crash between the drop and the commit still leaves the table in `finishedcopy` without a slot. The cost is a local WAL flush per applied transaction on the destination, which group commit absorbs; the source never waits.
2. **Detect a copied table without its slot.** `progress` reports, for each table, whether its table-sync slot exists on the source and whether a walsender holds it. In `syncing`, while the subscription is enabled, a table in `finishedcopy` whose slot is missing is recorded (`slotless_since` in `tenant_moves.replication`). A worker that finishes normally shows this for a few milliseconds between its drop and its commit, so the move aborts only when it lasts 3 rechecks (`SLOTLESS_RECHECKS`) and at least 30 s (`SLOTLESS_MIN_GRACE`), naming the tables. The floor matters when rechecks come back to back: a mover resumed right after another died rechecks at once, and the same brief gap seen twice must not abort the move. It does not wait silently until `max_sync_hours`. Restarting that table's copy instead is not possible without editing PostgreSQL's catalog; aborting before the fence is always safe.
3. **Restart a stopped table sync.** In `syncing`, a subscription disabled before every table is `ready`, with no apply error, is a table sync that a worker error stopped. The mover restarts it rather than aborting. A disabled subscription starts no worker, but a table-sync worker in the middle of its copy, its slot idle meanwhile, runs on until the copy ends. So `enable` first waits up to 3 s for the workers to stop (`pg_stat_subscription`) and leaves the tables whose worker still runs alone: without its slot such a table would end up as in item 2. If the apply worker itself still runs, it drops nothing. It then terminates the walsenders still holding the table-sync slots of the other unfinished tables. Then it drops the idle slots of the tables still in `init` or `data`, waiting up to 3 s for the terminated walsenders to exit. Their copy starts over with a new slot and snapshot either way; the slots of tables past the copy are kept, and their workers resume from them. `enable` then enables the subscription. The slots are named exactly (`pg_<suboid>_sync_<relid>_<sysid>`, the destination's `system_identifier` from `pg_control_system()`). Two destinations built from the same migrations can share subscription and relation OIDs, so a pattern without `<sysid>` could drop another move's slot from the same source.
4. **Judge sync errors by the restarts.** With `disable_on_error` every sync error stops the sync. PostgreSQL commits the disable before the stopped worker's error count reaches the statistics, so a count read with the disable may still grow. `syncing` therefore never aborts on the count. When every table is `ready` it records the count in `tenant_moves.replication` (`excused_sync_errors`), next to `sync_restarts`. Those errors never fail a later step (pass 2 included), and any error beyond them still aborts.
5. **Bound the restarts.** A persistent error (a row the destination already holds, a missing privilege) stops every attempt. After 5 counted restarts (`MAX_SYNC_RESTARTS`, a constant: a crash costs one or two) the move aborts, as it does past `move.online.max_sync_hours`. A restart is not counted while a walsender still holds a table-sync slot of an unfinished table. A subscriber lost without a TCP reset leaves its walsender holding the slot until `wal_sender_timeout` (60 s), and each new worker stops on the active slot, which is no failure of the sync. `enable` terminates that walsender anyway. The other checks of `syncing` (a lost slot, retained WAL, the time limit) apply before a restart.

The source teardown still drops every `pg_<suboid>_sync_%` slot of the recorded subscription OID. The source does not know the destination's system identifier, and recording it would need a migration. A colliding move's sync slot dropped this way stops that move's sync: decisions 2 and 3 then restart it or abort it, never leave it waiting.

`disable_on_error` stays: an apply error or a conflict still stops the subscription at once and aborts the move (L17).

Tested on a real pair:
- a worker meeting its stale slot stops the sync, and `enable` completes it;
- `enable` drops such a slot before any worker meets it;
- `enable` terminates a walsender still holding such a slot, then drops it;
- `enable` leaves a slot with the same subscription and relation OIDs but another system identifier alone;
- a subscriber crashed mid-sync (an immediate shutdown) completes within the restarts.

WAL retention: online moves require `max_slot_wal_keep_size` to be set (not `-1`) on the source. The mover samples retained WAL (`pg_current_wal_lsn() - restart_lsn` of the move's slots) every 5 s and aborts at `move.online.max_retained_wal_fraction` (0.5) of it, long before PostgreSQL would invalidate the slot; a slot that is `lost` anyway aborts the move. The departed purge on a source refuses to run while a `move_replication` row of the tenant exists there, because the purge's `DELETE`s would replicate.

### DDL lockout (L9)

Logical replication does not replicate DDL, and a schema change on one side breaks or corrupts the stream. `rustdrive migrate` takes a schema lock on each shard (advisory `0x5244_0006`, exclusive for the run) and refuses, naming the moves, while that shard has a `move_replication` row and a migration to apply. A shard whose schema is current is reported as current and not refused: no DDL runs on it, and a node's `serve --migrate-on-start` (the same guarded path) must keep starting while its shard takes part in a move. `preparing` writes those rows under the same lock (shared, transaction-scoped), so a move and a migration never overlap. `rustdrive migrate --abort-online-moves` aborts them first (always safe before cut-over). Phase 8's `planned` check of equal migration sets stays, and `verifying` re-checks it. DDL run by hand is out of contract; if it changes a published table the apply errors and the move aborts.

### Prerequisites, fallback and security (L12, L13)

The probe (`postgres/src/moves/logical/prereqs.rs`) checks on the source: `server_version_num ≥ 160000`, `wal_level = logical`, free `max_replication_slots` and `max_wal_senders` for one slot plus `max_sync_workers_per_subscription` sync slots, `max_slot_wal_keep_size > 0` (0 lets a slot keep no WAL; the mover treats a limit of 0 as exceeded), and that the replication role exists with `REPLICATION` and `SELECT` on every published table; on the destination: the version, free `max_logical_replication_workers`, and that the mover's connection may create subscriptions. Reachability is proven by creating the subscription; a connection error there aborts cleanly. `rustdrive admin shard check-replication <from> <to>` runs the probe without moving anything.

Least privilege:
- **Replication role** on each shard (`rustdrive_replication`, created by the operator; migration 1204 grants it `SELECT` on the manifest's published tables when it exists): `LOGIN REPLICATION`, no other privilege, no `BYPASSRLS` (phase 8 adds no RLS). `pg_hba.conf` admits it only with `hostssl <database> rustdrive_replication <peer shard CIDR> scram-sha-256`.
- **Transport**: the subscription's connection uses `sslmode=verify-full` with the CA the operator installs on the destination server; the mover refuses another `sslmode` unless `move.online.allow_insecure_transport = true` (kind and CI only). The URL must hold exactly one `sslmode` (keys percent-decoded as libpq reads them), so a repeated or encoded key cannot override `verify-full`. The flag is honoured in every build, release included, because kind and CI run release images; startup warns for each shard it relaxes, and the docs forbid it in production.
- **Secrets**: `database.shards.<id>.replication_url_file` (how other shards reach this one as publisher) and `database.shards.<id>.move_admin_url_file` (the schema-owner connection that creates publications and subscriptions; defaults to the role `rustdrive migrate` uses). Both only as `*_file`, mounted only on worker pods that run the mover; API nodes never hold them. The connection string ends up in the destination's `pg_subscription.subconninfo`, readable only by superusers, and is removed with the subscription; it is never logged and never stored in the catalog.

### Observability (L18)

Contract first: W1-CORE adds these to `deploy/observability/metrics.yaml` (worker role, `condition: an online move is running`, never a tenant label; `shard` is the source shard):

| Metric | Type | Labels | Meaning |
| --- | --- | --- | --- |
| `rustdrive_tenant_move_replication_lag_bytes` | gauge | `shard` | Source WAL not yet confirmed by the move's subscription |
| `rustdrive_tenant_move_replication_lag_seconds` | gauge | `shard` | The walsender's `flush_lag` for the subscription |
| `rustdrive_tenant_move_retained_wal_bytes` | gauge | `shard` | WAL held by the move's slots, main and table-sync |
| `rustdrive_tenant_move_sync_tables` | gauge | `state` (`init`, `data`, `finished`, `sync`, `ready`) | Tables of running online moves by sync state |
| `rustdrive_tenant_move_apply_errors_total` | counter | `shard`, `kind` (`apply`, `sync`, `conflict`) | Errors seen in `pg_stat_subscription_stats` on the destination |
| `rustdrive_tenant_move_fence_attempts_total` | counter | `result` (`cut_over`, `unfenced`, `aborted`) | Fence attempts of online moves |
| `rustdrive_tenant_move_orphaned_objects` | gauge | `shard`, `kind` (`publication`, `subscription`, `slot`) | Replication objects the janitor found without a running move |
| `rustdrive_tenant_move_post_verify_total` | counter | `result` (`matched`, `mismatch`, `incomplete`, `skipped`) | How verification pass 3 ended (`skipped`: verified in full under the fence); added by W2-VERIFY |

Existing phase-8 entries change: `rustdrive_tenant_moves{state}` gains the online steps; `rustdrive_tenant_move_step_seconds` and `rustdrive_tenant_fenced_seconds` gain `mode` (`fenced`, `online`), and the fenced histogram gains buckets below 1 s (`0.1, 0.25, 0.5, 1, 2, 5, …`). Alerts: lag above the threshold for 30 min, retained WAL over 80 % of the mover's limit, any orphaned object for an hour, an online fence over 2 s, a pass-3 mismatch (`increase(rustdrive_tenant_move_post_verify_total{result="mismatch"}[1h]) > 0`).

### Testing (L19, L20, L21)

- **Facts first** (E-LOGICAL-FACTS, against `main` now): a test file proving every PostgreSQL behaviour the table above relies on, on PostgreSQL 17 with `wal_level = logical`: row-filtered initial copy, `TRUNCATE` not published, replica-only triggers firing in table sync and apply while ordinary and foreign-key triggers do not, teardown with the publisher down, sync-slot naming, origin progress after a logical message, slot invalidation at `max_slot_wal_keep_size`. If one fails, the design changes before code is written.
- **CI**: `.github/workflows/online-move.yml` starts two PostgreSQL 17 containers with `-c wal_level=logical -c max_slot_wal_keep_size=…` (GitHub service containers cannot pass server arguments, so they are started by a step).
- **kind**: both shard servers with `wal_level = logical`, a replication role, TLS from the test issuer, and a NetworkPolicy allowing `s1` → `s0` and `s0` → `s1` on 5432. Deviation on kind only: pod IPs are not stable, so `pg_hba.conf` admits `rustdrive_replication` from the pod CIDR (`10.244.0.0/16`) rather than the peer's address, and the policy restricts the primaries' egress, not ingress to 5432; the role's password and TLS still guard it. Production restricts both to the peer shard servers (docs/ops/scaling.md).
- **Chaos** (nightly `scale.yml`): kill the destination's PostgreSQL mid-sync (replication resumes; the move finishes or aborts with zero replication objects left), shrink `max_slot_wal_keep_size` and stall the subscriber (the move aborts before the slot is lost, the source disk stays bounded), kill the mover in every online step (another node resumes), an online move under the mixed load (no lost upload, exactly-once webhooks, cursor continuity, `audit verify`, fence within budget).
- **Isolation**: the destination holds no row of any tenant that was not moved; the publication's definition is checked against the manifest.
- **Fallback**: with `wal_level = replica` on the source, `--mode auto` runs a fenced move and `--mode online` refuses naming `wal_level`.

## Ports and adapters

| Use case | Ports | Adapters |
| --- | --- | --- |
| Online move steps | `TenantDirectory`, `TenantMover` (phase 8), `TenantReplicator` (new: `probe`, `start`, `progress`, `emit_marker`, `applied_through`, `detach`, `teardown`), `SingletonLock` (catalog) | `PgTenantReplicator` (`postgres/src/moves/logical/**`), `FakeTenantReplicator` |
| Incremental and post-cut-over verification | `TenantMover::checksum` (phase 8), `TenantReplicator::applied_keys`, `AuditLog` | `PgTenantMover`, `PgTenantReplicator` |
| Replication janitor | `TenantReplicator::list_objects`, `teardown`, `TenantDirectory` | `PgTenantReplicator`, `PgTenantDirectory` |
| Migrate guard | — (binary) | `postgres/src/migrate_guard.rs` |

## Risks / Trade-offs

| Risk | Mitigation |
| --- | --- |
| A slot retains WAL until the source disk fills (new) | Bounded `max_slot_wal_keep_size` required; the mover aborts at half of it; retained-WAL metric and alert; janitor; `idle_replication_slot_timeout` on 18 |
| A replicated `TRUNCATE` or a wrong filter copies or erases other tenants' rows (new) | `publish` without `truncate`; the publication read back and compared to the manifest before subscribing; the isolation test; Rustdrive never truncates tenant tables outside tests |
| Schema drift during a move (new) | Migrate lockout under a shard schema lock; equal migration sets checked at `planned` and `verifying`; apply errors abort |
| Replicated events re-dispatched after cut-over (new) | The replica-only `moved_in` trigger; verification checks `moved_in` above `verified_seq` (or the lowest applied event, when lower), pass 1 below |
| The fence grows with the tenant (drain or verification) | Claims paused before the fence; incremental verification; hard fence cap with unfence and retry |
| Verification after cut-over finds a mismatch it cannot undo | Pass 1 and pass 2 run before; pass 3 keeps the source rows past retention and alerts; `--verify full` and automatic full verification for small tenants |
| Decoding the whole source WAL costs source CPU and I/O during a move | One online move per source shard by default; moves are operator-scheduled; lag and step metrics |
| A source failover loses the slot | `failover = true` where standbys sync slots (≥ 17); otherwise the move aborts and is started again |
| Replication credentials leak | Dedicated role with `REPLICATION` and `SELECT` only, TLS `verify-full`, `*_file` secrets on mover nodes only, `subconninfo` readable only by superusers and dropped with the subscription |
| Audit chain contention or forks (register, phases 1, 7, 8) | Unchanged: one audit writer per shard; replicated audit rows are verified (pass 2 tail, pass 3 full) and `audit verify` runs for every tenant in the gate |

## Migration Plan

1. Operators enable `wal_level = logical` on every shard (a restart, done in a maintenance window or with the shard's own failover), set `max_slot_wal_keep_size`, create `rustdrive_replication`, open `hostssl` rules between shard servers, and configure `replication_url_file` and `move_admin_url_file`.
2. Deploy the phase-9 binary; `rustdrive migrate` applies shard 1200–1209 (additive: tables, replica-only triggers, a column, grants) and catalog 1240–1244. The previous binary still runs: replica-only triggers never fire for it, and the new column has a default.
3. `rustdrive admin shard check-replication s0 s1`, then `rustdrive admin tenant move --mode auto`.
4. A later release applies 1210–1214 (drop the legacy shard tables), only after one release reads them from the catalog only.

Rollback: before an online move has started, the phase-8 binary runs against the migrated schema. With a move running, abort it first (`move-abort`, or `migrate --abort-online-moves`); the janitor cleans anything left.

## Open Questions

See [streams.md](streams.md) section 1; each has a recommended answer that the plan assumes.
