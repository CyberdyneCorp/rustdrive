# Upgrade notes

How schema changes are ordered across releases, and what each one asks of an operator. How an
upgrade runs (the migrate Job, then the rolling Deployments) is in [`helm.md`](helm.md#upgrades);
`rustdrive migrate` is described in [`../operations.md`](../operations.md).

## Expand, then contract

A rolling upgrade runs old and new pods side by side against the same, already migrated, schema.
So a change that moves data or stops using a table is split over two releases:

1. **Expand**: the new schema is added and the code reads and writes only the new place. The old
   table stays, so the old pods of the rollout keep working.
2. **Contract**: a later release drops what the previous release stopped using. It must not be
   installed before every pod runs a release that no longer reads the dropped object.

Never skip the expand release when upgrading across a contract: upgrade to it first, let the
rollout finish, then upgrade to the release holding the contract.

Like every migration, a contract step is DDL: `rustdrive migrate` refuses it on a shard that
takes part in an online tenant move (phase 9, the migrate lockout). Let the moves finish, or
abort them with `rustdrive migrate --abort-online-moves`
([online moves](sharding/online-moves.md#aborting-online-moves-before-an-upgrade)).

## Legacy shard `rate_limits` and `ipfs_worker_heartbeats` (shard migration 1210)

| | Release | What changes |
| --- | --- | --- |
| Expand | Phase 8 (tenant sharding) | The share-link rate-limit windows and the IPFS worker heartbeats are read and written only in the catalog (`rustdrive_catalog.rate_limits`, `rustdrive_catalog.ipfs_worker_heartbeats`, catalog migration 1152), shared by the nodes of every shard. The shard's tables (migrations 0420, 0900) are left in place, unused. |
| Contract | Phase 9 (online tenant move) | Shard migration 1210 drops `public.rate_limits` and `public.ipfs_worker_heartbeats` on every shard, with whatever rows they still hold (expired windows and old heartbeats, which nothing reads). |

- Install the phase-9 release only on an installation already running the phase-8 release: a
  pod older than phase 8 still writes the shard's tables and fails once they are gone (share
  links with passwords, failed opens and file-request uploads answer 500; IPFS workers never
  become ready).
- The catalog's tables of the same names are not touched. In a single-database installation
  they live in the `rustdrive_catalog` schema of shard `s0`'s database; the migration names
  `public.` explicitly.
- Nothing to back up: the dropped rows are transient (minute-long windows, 15 s heartbeats).
- The migration takes an `ACCESS EXCLUSIVE` lock on the two tables only, with a 2 s lock
  timeout; if it times out, run `rustdrive migrate` again.
- Tests: `crates/adapters/postgres/tests/legacy_contract.rs` (the drop with rows, the catalog
  copies serving afterwards, the move manifest, the migrate guard) and
  `crates/bin/rustdrive/tests/legacy_drop_lockout.rs` (`rustdrive migrate` refuses the drop
  during an online move).
