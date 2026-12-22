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

## `tenants.quota_bytes` (shard migrations 1300–1304)

| | Release | What changes |
| --- | --- | --- |
| Expand | Quotas and usage metering | Migration 1300 creates `tenant_quotas`, `tenant_usage`, `user_usage` and `usage_snapshots`; 1301 gives every tenant a zero, never-reconciled `tenant_usage` row and a `tenant_quotas` row on the fallback status; 1302 copies every non-null `tenants.quota_bytes` into `tenant_quotas.override_bytes` (reason `migrated from tenants.quota_bytes`, by `migration:1302`); 1303 builds `versions_by_creator` concurrently; 1304 adds the operator-recorded plan to `tenant_quotas` (`operator_plan`, its expiry, who and when; all nullable). Enforcement never reads `tenants.quota_bytes`; the column stays, and the operator API reports it until it reports the effective limit instead. |
| Contract | A later release | Drops `tenants.quota_bytes`, once no pod reads it. |

- `tenants.quota_bytes` was never enforced; from this release the copied value is the tenant's
  operator override, which replaces its plan's limit ([quotas](../quotas.md)).
- A migrated tenant's counters start unreconciled: nothing is refused and no level event is
  written for it until the first `usage.reconcile` pass recomputes them from its versions and
  uploads. A tenant created by this release starts reconciled (it stores nothing yet).
- 1300 to 1302 and 1304 run with `lock_timeout = 10s` (1304 only adds nullable columns); 1302 updates only the new `tenant_quotas` and
  reads `tenants`. 1303 runs outside a transaction (`CREATE INDEX CONCURRENTLY`) and takes no
  lock that blocks writes to `versions`.
- The four tables are tenant rows: a tenant move copies them (rule `Copy`) and an online move
  replicates them.

## Retention and legal hold (shard migrations 1400–1408)

| | What changes |
| --- | --- |
| 1400 | Creates `tenant_retention`, `retention_policies`, `legal_holds` and `legal_hold_targets`, and gives every tenant its `tenant_retention` row. A trigger on `tenants` adds the row of every later tenant, also of one a pod of the previous release creates during the rollout. |
| 1401 | The functions that say what a hold covers, and the triggers that refuse to delete it: `BEFORE DELETE` on `nodes` and `versions`, `BEFORE UPDATE` on `blobs` (the wrapped key erased) and `tenant_keks` (a key destroyed), and on the hold tables anything but adding rows and lifting a hold once. |
| 1406 | The functions that say which trash and which versions a policy makes due, and the action `retention.policy` in the check of `confirmation_tokens`. |
| 1407 | The index `versions_replaced` on `versions` (files with more than one version), for `versions.prune`. |
| 1408 | The index `nodes_by_current_version` on `nodes`. Deleting a version no longer reads every node of the organization: 500 files of one with 100,000 nodes took about 4 s. |

- An upgrade creates no policy and no hold, so nothing is deleted, kept or refused that was not
  before.
- 1400 waits at most 10 s for its locks on `tenants` and `nodes`, 1401 at most 2 s for each of
  `nodes`, `versions`, `blobs` and `tenant_keks`; both hold them, which blocks writes to those
  tables, until they commit, milliseconds later. A run that times out changes nothing: run
  `rustdrive migrate` again. 1406 waits at most 10 s for `confirmation_tokens`.
- 1407 and 1408 run outside a transaction (`CREATE INDEX CONCURRENTLY`) and take no lock that
  blocks writes to `versions` or `nodes`.
- A worker has one more singleton, `versions.prune`: raise `database.lock_connections` if it is set
  to exactly the registered singletons plus 4; the default 32 fits.
- Create policies once every worker runs the new release. An older worker purges the trash by
  `drive.trash_retention_days` alone, whatever a policy says.
- Run `deploy/pyloros/setup.sh` once for the two new permissions. Rustdrive does not give
  `drive.admin.legal_hold` to administrators by itself: until setup has run, nobody can place a
  hold ([authz.md](../authz.md#separating-legal-holds-from-administration)).
- Place holds only once every pod runs the new release. The triggers protect held content from
  older pods too, but those answer a refused deletion with `500` instead of `409 retained`.
- Going back to the previous release keeps the tables and the triggers: existing holds stay in
  force.
- Three answers change for API clients. Emptying the trash (`DELETE /v1/trash`) is `200` with
  `{"deleted", "kept"}` instead of `204` without a body. S3 refuses `x-amz-object-lock-*` headers
  on writes, and version IDs other than `null` and the governance bypass on deletes, with `501`
  instead of ignoring them ([s3.md](../s3.md#differences-from-amazon-s3)).
- The triggers bind the API role `rustdrive_api`, which cannot disable them. They do not bind
  someone who connects as the owner of the tables and disables them.
- The four tables are tenant rows: a tenant move copies them (rule `Copy`) and an online move
  replicates them. On a shard where the tenant is `importing` or `departed` the triggers let the
  move's clean-up and the departed purge delete.
- Tests: `crates/adapters/postgres/tests/migrations_retention.rs` (a populated shard, plain SQL
  as the API role) and `retention.rs`.

## Thumbnails (shard migration 1500)

| | What changes |
| --- | --- |
| 1500 | Creates the empty table `thumbnails`: one row per content and size, naming the picture's blob, or why there is none. Its two keys to `blobs` (the content and the picture) do not cascade. |

- An upgrade makes no thumbnail: one is made the first time somebody opens a folder with the
  picture in it. Nothing is back-filled and uploads do not change.
- 1500 waits at most 10 s for its locks on `tenants` and `blobs`, which it holds, blocking writes
  to them, until it commits, milliseconds later. A run that times out changes nothing: run
  `rustdrive migrate` again.
- `thumbnails.enabled` is `true` by default, after an upgrade too. On an installation with more
  than one node, start with `thumbnails.enabled = false` and turn it on once every node runs the
  new release: an older node's blob shred would leave a thumbnail's key alive, and an older
  worker's blob GC fails, and retries on its next pass, on content that has a thumbnail.
- Going back to the previous release: purge the thumbnails first
  (`rustdrive admin thumbnails purge`), then go back. The table stays.
- The table holds tenant rows: a tenant move copies it (rule `Copy`) and an online move
  replicates it; the pictures' objects stay where they are, since shards share the bucket.
- Tests: `crates/adapters/postgres/tests/migrations_thumbnails.rs` (a populated shard, the keys
  and checks as the API role) and `thumbnails.rs`.

## AI insights (shard migration 1600)

| | What changes |
| --- | --- |
| 1600 | Creates three empty tables: `tenant_ai` (an organization's consent), `ai_insights` (one row per content: which blob holds its insights, or why there are none) and `ai_usage` (files and tokens per organization and day). No key cascades. None of them holds a file's text or name. |

- An upgrade sends nothing anywhere. `ai.enabled` is `false` by default, and once it is `true`
  each organization still has to consent ([settings](../operations.md)).
- 1600 waits at most 10 s for its locks on `tenants` and `blobs`, which it holds, blocking writes
  to them, until it commits, milliseconds later. A run that times out changes nothing: run
  `rustdrive migrate` again.
- On an installation with more than one node, turn `ai.enabled` on once every node runs the new
  release: an older node's blob shred would leave the key of the content's insights alive, and an
  older worker's blob GC fails, and retries on its next pass, on content that has a row in
  `ai_insights`.
- The new permission `drive.admin.ai` is implied by the role `admin`: administrators have it
  without running `deploy/pyloros/setup.sh`. Run setup once to add the permission to Pyloros'
  catalog, which is needed only to grant it to a role other than `admin`.
- Going back to the previous release keeps the tables, which it does not read. While they are
  empty nothing else is needed.
- The three tables hold tenant rows: a tenant move copies them (rule `Copy`) and an online move
  replicates them, so a moved organization keeps its consent and nothing is sent twice. The
  insights' objects stay where they are, since shards share the bucket.
- Tests: `crates/adapters/postgres/tests/migrations_ai.rs` (a populated shard, the keys and
  checks as the API role) and `ai.rs`.
