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
move with their tenant between shards, objects never move (keys are `t/{short_id}/…`), so a
shard restore never needs an object-store restore of its own.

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
   `shard_unavailable` while it is down; other shards' tenants are unaffected).
2. Restore the shard's cluster to the chosen point in time with the PITR tooling. The restored
   database keeps its identity rows, so nodes accept it as the same shard.
3. Check that its schema is current: `rustdrive migrate` (it applies nothing when it is).
4. Run `rustdrive admin catalog reconcile`. A shard restored to a point before a tenant moved
   away holds that tenant `active` again while the destination holds it too: reconcile reports
   the conflict. Resolve it as in [Two shards claim one tenant](#two-shards-claim-one-tenant).
   A shard restored to a point before a tenant moved **in** no longer holds it: the tenant's
   writes since the move are on no shard, and its content must come from the destination's
   backup at a later point.
5. Run `rustdrive admin catalog rebuild` if reconcile reported routing-key differences (keys
   created or revoked after the restore point).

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
`active`, accepting tenants, weight 1; set them again with `rustdrive admin shard set` and
`shard drain`. Move history is gone.

The rebuild reads every configured shard; the configuration must name every shard that holds
tenants (`database.shards.<id>`). It refuses to run if a shard does not answer or if a
configured database is not the shard its configuration names (its identity says another shard
or another installation): nothing is written in either case.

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
unpublished. A key the catalog holds that no shard holds is removed once it is older than one
hour (a younger one may be a reservation whose shard commit is still in flight;
`catalog.routes_reconcile` removes it later). Placements that no configured shard holds are
reported and left as they are, except `provisioning` ones, which the next request completes.

Every change is written in one transaction, and each changed placement notifies the routing
caches of every node (`rustdrive_placements`). Running the rebuild again changes nothing.

`rustdrive admin catalog reconcile` derives the same placements and keys and prints every
difference without writing anything; it exits non-zero when there is one. Run it after any
restore, and from monitoring if you like.

## Two shards claim one tenant

A restore can leave a tenant `active` on two shards (a source restored to before the move, or
a destination restored over a source that was not departed). Choosing either would be a guess,
and the wrong one loses writes. The rebuild therefore:

- reports `conflict: tenant <id> (org <org>) is claimed by shards s0, s1; left unavailable at
  epoch <n>` and exits non-zero after writing everything else;
- keeps the tenant's placement on the shard it names (or places it on the lowest-named claimant
  if the catalog has none) but at an epoch above every claimant's residency epoch.

A shard's gate admits a tenant only when the placement's epoch is not above the shard's own
residency epoch for it, so both claimants refuse the tenant (`tenant_not_here`) and its clients get 503 `shard_unavailable`
until an operator decides. Repeated rebuilds keep the same epoch.

To resolve it, compare the two copies (the audit chain head of each is a good start:
`rustdrive admin report audit`), keep the right one and mark the other departed on its shard:

```sql
UPDATE tenant_residency SET state = 'departed', changed_at = now()
WHERE tenant_id = '<tenant>';
```

then run `rustdrive admin catalog rebuild` again: the tenant is placed on the remaining shard
at that shard's epoch. The departed copy's rows stay inert until `tenants.departed_purge`
removes them after `move.source_retention_hours`; it never deletes objects.

## The procedure, tested

`crates/bin/rustdrive/tests/catalog_rebuild.rs` runs this guide's catalog restore end to end:
a tenant with a share link is moved from `s0` to `s1` (staged as the mover leaves it), the
catalog is restored from a copy taken before the move, and `catalog rebuild` points the tenant
at `s1` at epoch 2, its share link's routing key at the tenant, `s1`'s gate admits it and `s0`'s
refuses it, and the link opens on a node serving `s1`. The same file covers two shards claiming
one tenant and a configured shard whose database is another shard.
