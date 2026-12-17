# Backups, restore and catalog rebuild

A sharded installation has one database per shard plus the catalog (in a single-database
installation, the catalog is the schema `rustdrive_catalog` inside shard `s0`'s database). Each is
backed up and restored on its own. This guide says what each backup holds, how to restore one
without the others, and how to rebuild the catalog from the shards. Design: decision T21 in
[streams.md](../../../openspec/changes/phase-8-tenant-sharding/streams.md); topology in
[README.md](README.md).

## What lives where

| Database | Holds | Source of truth for |
| --- | --- | --- |
| Shard `<id>` | Every row of its tenants (files, versions, events, audit chain, keys wrapped by the KMS), `tenant_residency`, and its identity in `schema_meta` (`shard_id`, `installation_id`) | Which tenants it owns (`tenant_residency`), and all tenant content |
| Catalog | `shards` (the registry: state, intake, weight), `tenant_placements`, `routing_keys`, `tenant_moves`, `catalog_meta` (`installation_id`), `rate_limits`, `ipfs_worker_heartbeats` | The shard registry and move history only |

Everything else in the catalog can be derived from the shards: placements from each shard's
`tenant_residency` and `tenants` rows, routing keys from the shards' `share_links`,
`file_requests`, `access_keys` and `sites`. Rate-limit windows and IPFS heartbeats are
short-lived and rebuild themselves. Only the shard registry's states and weights and the move
history are lost if the catalog is lost without a backup.

Object storage (RustFS), Pyloros and the KMS are not sharded; back them up as before. Blob rows
move with their tenant between shards, objects never move (keys are `t/{short_id}/…`), so the
object store is not backed up or restored per shard. A shard restored to a point before blob GC
deleted objects it still references does need those objects back: the restored blob rows point
at objects GC removed after the restore point. Restore them from the object store's versioning
or backup to the same point. A restore point less than `gc.grace_hours` old needs none: GC
deletes an object only a grace period after its blob became unreferenced ([blob GC](../gc.md):
keep the grace period at least as long as the restore window).

## Backups

- **Each shard**: continuous archiving with point-in-time recovery (PITR), as for the single
  database of phases 1–7: a base backup plus WAL archiving per PostgreSQL cluster, with the
  operator's tooling (pgBackRest, WAL-G, Barman or the managed service's PITR). Shards are
  independent: their backups need not be taken at the same moment.
- **The catalog**: PITR as well when it has its own cluster. It is small (one row per tenant,
  one per routing key), so a nightly logical dump is a cheap second copy:

  ```sh
  pg_dump --format=custom --schema=rustdrive_catalog \
    --file=catalog-$(date +%F).dump "$CATALOG_URL"
  ```

  In a single-database installation the catalog is inside `s0`'s backup already.
- Keep the database roles (`rustdrive_api`, `rustdrive_audit_writer`) in the cluster-level
  backup (`pg_dumpall --roles-only`), as before.

## Restoring one shard

1. Stop the nodes' traffic to the shard if it is still up (its tenants get 503
   `shard_unavailable` while it is down; other shards' tenants are unaffected). Keep workers
   off the restored shard until step 4 reports no conflict: set `worker.shards` on every worker
   node to the other shards (empty means every configured shard). A restored copy of a tenant that another shard also holds `active` would
   otherwise run jobs and blob GC for it, and GC of the older copy treats objects uploaded
   after its restore point as orphans.
   Set `retention.paused` too, before any node or worker starts on the restored database
   ([why](#legal-holds-after-a-restore)).
2. Restore the shard's cluster to the chosen point in time with the PITR tooling. The restored
   database keeps its identity rows, so nodes accept it as the same shard.
3. Check that its schema is current: `rustdrive migrate` (it applies nothing when it is).
   An installation with one database (`database.url`) goes on with step 6: it serves its tenants
   without asking the catalog, so reconcile has nothing to settle there. It answers
   `the catalog is not initialized`, or lists tenants that were never placed.
4. Run `rustdrive admin catalog reconcile`. A shard restored to a point before a tenant moved
   away holds that tenant `active` again while the destination holds it too: reconcile reports
   the conflict. Resolve it as in [Two shards claim one tenant](#two-shards-claim-one-tenant),
   then let the workers serve the shard again (`worker.shards`).
   A shard restored to a point before a tenant moved **in** no longer holds it: the tenant's
   writes since the move are on no shard, and its content must come from the destination's
   backup at a later point.
5. Run `rustdrive admin catalog rebuild` if reconcile reported routing-key differences (keys
   created or revoked after the restore point).
6. Recheck the legal holds, then end the pause ([below](#legal-holds-after-a-restore)).

## Legal holds after a restore

A database restored to a point before a [legal hold](../../retention.md) was placed has lost the
hold. What it kept may be in the trash with its period over, so the first `trash.purge` would
delete it, and nothing in the database shows that it was restored. So the pause comes before the
first start, and the holds are compared with a copy of the audit log before it ends. This applies
to a single database and to each shard.

**Before anything happens:** export every organization's audit log regularly and keep it outside
the installation: `GET /v1/admin/audit/export` ([audit](../../audit.md#api)), or the export of the
TUI's Admin → Audit. The token needs `drive.admin.audit` **and** `drive.admin.legal_hold`: without
the second the entries about holds are `restricted` and the recheck refuses the file. Keep the
export at least as long as the database's backups. A hold placed after the newest export and after
the restore point is lost for good, so export at least as often as that is acceptable.

**After the restore:**

1. Set `retention.paused = true` (`RUSTDRIVE_RETENTION__PAUSED=true`) on every worker node
   **before its first start** on the restored database. `trash.purge`, `versions.prune` and blob GC
   then delete nothing. Check it with the workers' configuration:

   ```console
   $ rustdrive admin retention status
   shard s0: automatic deletion stopped (paused), database time 2026-12-16T12:00:00Z, 3 active legal holds
   ```

2. Deletions that people ask for are not paused. Keep users out until step 4 if a lost hold's
   content must not be at risk, for example by not starting the `api`, `s3`, `dav` and `mcp` roles
   for them yet.
3. For each organization on the restored database, compare the holds with its newest export:

   ```console
   $ rustdrive admin retention recheck --tenant ORG_ID --audit-export audit.jsonl
   tenant ORG_ID: audit export entries 1 to 930, until 2026-12-16T09:00:00Z

   place again: "Case 2026-114" 0194…, 2026-12-15T10:00:00Z by user-1
     folder 0193…
     file 0195… (not in this database)
     POST /v1/admin/legal-holds {"name":"Case 2026-114","reason":"…","targets":[{"nodeId":"0193…"}]}
   ```

   | It says | Do |
   | --- | --- |
   | `place again` | The hold is missing. Send the request it prints. The new hold has an ID of its own |
   | `add targets` | The hold is there without these targets. Send the request |
   | `lift again` | The hold was lifted after the restore point. Lift it if that still stands |
   | `placed and lifted since`, `placed again already` | Nothing |
   | `(not in this database)` | The file, folder, drive or user came after the restore point, or it is a shortcut: there is nothing to hold |

   The requests are for a person with `drive.admin.legal_hold`, so that the audit log names who
   placed the hold: `curl -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json"
   -d '…' https://drive.example.com/v1/admin/legal-holds`.

   The command refuses an export with a gap, with `restricted` entries, or that does not join the
   organization's log. The last means it is another organization's, or that it starts after the
   restore point: use one that starts earlier (an export from entry 1 always does).
4. Run the recheck again until it says `nothing to do` and exits 0.
5. Set `retention.paused = false` and restart the workers.

Policies changed after the restore point are back to their older rules. Compare them with the
export (`retention.policy_changed`) and set them again before step 5: an older, shorter period may
otherwise delete what the newer one kept.

`crates/bin/rustdrive/tests/retention_restore.rs` follows this section on served nodes in CI: a
database restored to before a hold was placed, extended and lifted, with 40 days gone by since.

## Restoring the catalog

When the catalog is lost or corrupt, restore its newest backup, then rebuild what changed since:

```sh
# Restore the dump (or the catalog cluster's PITR) into the catalog database.
pg_restore --clean --if-exists --schema=rustdrive_catalog \
  --dbname="$CATALOG_URL" catalog-2026-12-09.dump

# The restored catalog's schema must match this binary.
rustdrive admin catalog init        # applies pending catalog migrations, then rebuilds
# or, when no migration is pending:
rustdrive admin catalog rebuild
```

With no backup at all, `rustdrive admin catalog init` on an empty catalog database recreates
it: it adopts the installation ID the shards carry, registers every configured shard and
derives every placement and routing key. Shard states, intake and weights come back as
`active`, accepting tenants, weight 1; set them again with `rustdrive admin shard set`
(`--state active|draining`, `--accepts-tenants`, `--weight`) and `shard drain`. Move history is
gone.

The rebuild reads every configured shard; the configuration must name every shard that holds
tenants (`database.shards.<id>`). It refuses to run, writing nothing, if:

- a shard does not answer;
- a configured database is not the shard its configuration names (its identity says another
  shard or another installation);
- the catalog registers a shard (other than a `retired` one) or places a tenant on a shard that
  the configuration does not name. A shard that is gone for good can be named with
  `--skip-shard <id>`: its tenants' placements and routing keys are then left as they are;
- a tenant move is unfinished (`rustdrive admin tenant move-status`): wait for it or abort it.
  While the rebuild writes, no move starts or takes a step.

Run it with the movers otherwise idle. A placement that changes between the rebuild's read and
its write (a provisioning request, an operator's `tenant place`) is not overwritten: it is
reported (`its placement changed while the rebuild ran`) with its routing keys left as they
are, and the command exits non-zero; run it again.

## What `catalog rebuild` decides

For each tenant recorded in some shard's `tenant_residency`:

| What the shards say | Placement written |
| --- | --- |
| `active` on exactly one shard (others may hold it `fenced`, `importing` or `departed`) | That shard, at that shard's residency epoch, `active` |
| `fenced` on one shard and `active` on none (a move between fence and cut-over) | The fenced shard, `moving` |
| `active` on two or more shards, or `fenced` on two or more with none `active` | **Conflict**: reported, never guessed (below) |
| `importing` or `departed` only | Nothing; reported if the catalog places the tenant |

Routing keys are re-derived from the placed tenants' live keys: share links not revoked, file
requests not closed, access keys and app passwords, and slugs of sites that are not
unpublished. A key of a placed tenant that no shard holds is removed once it is older than one
hour (a younger one may be a reservation whose shard commit is still in flight;
`catalog.routes_reconcile` removes it later). Keys of tenants the rebuild does not place (those
it reports and leaves as they are) are never removed. Placements that no configured shard
holds are reported and left as they are, except `provisioning` ones, which the next request
completes.

Every change is written in one transaction, and each changed placement notifies the routing
caches of every node (`rustdrive_placements`). Running the rebuild again changes nothing.

`rustdrive admin catalog reconcile` derives the same placements and keys and prints every
difference without writing anything; it exits non-zero when there is one. Keys reserved less
than an hour ago that no shard holds yet are listed as notes, not differences, so a link being
created does not fail it. Run it after any restore, and from monitoring if you like.

## Two shards claim one tenant

A restore can leave a tenant `active` on two shards (a source restored to before the move, or
a destination restored over a source that was not departed). Choosing either would be a guess,
and the wrong one loses writes. The rebuild therefore:

- reports `conflict: tenant <id> (org <org>) is claimed by shards s0, s1; left unavailable at
  epoch <n>` and exits non-zero after writing everything else;
- keeps the tenant's placement on the shard it names (or places it on the lowest-named claimant
  if the catalog has none) but at an epoch above every claimant's residency epoch.

A shard's gate admits a request transaction on an `active` copy only when the placement's
epoch is not above the shard's own residency epoch for it, so neither `active` claimant admits
the tenant's requests (`tenant_not_here`) and its clients get 503 `shard_unavailable` until an
operator decides. Repeated rebuilds keep the same epoch.

The epoch does not stop everything:

- a `fenced` copy admits reads at any epoch (the conflict of two `fenced` copies serves reads
  from the placed shard);
- shard-bound workers (jobs, blob GC and its orphan reconciliation of `t/{short_id}/`, the
  audit writer, the webhook dispatcher) check only that the copy is `active`, never the epoch,
  so they keep running on both copies. Two copies' GC against one object prefix can delete the
  live copy's objects.

So the first step, before anything else, is to fence both copies, on each claimant's shard
(under the tenant's gate lock, so no transaction in flight writes after it):

```sql
BEGIN;
SELECT pg_advisory_xact_lock(1380188165, rustdrive_tenant_lock_key('<tenant>'));
UPDATE tenant_residency SET state = 'fenced', changed_at = now()
WHERE tenant_id = '<tenant>';
COMMIT;
```

A fenced copy runs no jobs and no GC; only the drain tasks (audit writer, webhook dispatcher,
outbox relay) still run for it, and they delete nothing. Alternatively keep workers off the
restored shard (`worker.shards`) until the conflict is resolved.

To resolve it, compare the two copies (the audit chain head of each is a good start:
`rustdrive admin report audit`), keep the right one, mark the other `departed` and the kept
one `active` again, each on its own shard with the same statement (`state = 'departed'`,
`state = 'active'`), then run `rustdrive admin catalog rebuild` again: the tenant is placed
on the remaining shard at that shard's epoch. The departed copy's rows stay inert until `tenants.departed_purge`
removes them after `move.source_retention_hours`; it never deletes objects.

## The procedure, tested

`crates/bin/rustdrive/tests/catalog_rebuild.rs` runs this guide's catalog restore end to end:
a tenant with a share link is moved from `s0` to `s1` (staged as the mover leaves it), the
catalog is restored from a copy taken before the move, and `catalog rebuild` points the tenant
at `s1` at epoch 2, its share link's routing key at the tenant, `s1`'s gate admits it and `s0`'s
refuses it, and the link opens on a node serving `s1` alone and, through the rebuilt
catalog's routing key and placement, on a node serving both shards. The same file covers two shards claiming one tenant (fencing both copies
and resolving the conflict), a configured shard whose database is another shard, a registered
shard missing from the configuration, an unfinished move, and a placement that changes while
the rebuild runs.
