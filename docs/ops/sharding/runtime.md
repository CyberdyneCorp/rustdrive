# Per-shard runtime

How a node runs when it serves several shards: workers, pools, events, readiness and
migrations (phase 8, decisions T11–T14 and T23; tasks 4.1–4.6). The [overview](README.md)
covers the topology and the configuration forms.

A node with one shard (the single-database form, or `database.shards` with one entry) runs as
it always did: everything below holds with that one shard, the catalog is not consulted to
route, and readiness reports `database`.

## What exists once per shard

Each shard a node opens gets its own copy of everything that depends on a single database:

| Piece | Per shard | Notes |
| --- | --- | --- |
| Primary pool | `database.shards.<id>.max_connections` | lazy: nothing connects until used |
| Lock pool (worker) | `database.shards.<id>.lock_connections` | must fit the registered singletons plus 2 |
| Audit chain writer | its `audit_url` (else `url`) | singleton `audit.writer` on the shard's lock pool |
| Replica | optional `replica_url` | see [Replicas](#replicas) |
| Event bus | one `LISTEN` connection | wakes that shard's subscribers only |
| Decision cache and its invalidator | one | follows the shard's event bus |
| Change-stream hub | one | `GET /v1/changes/watch` opens on the tenant's shard |
| Job runner and singletons | one (worker) | claims jobs from the shard's queue |

The catalog has its own pool (`database.catalog.max_connections`) on nodes with more than one
shard.

### Connection budget

Per node, add up for every shard it opens: `max_connections`, plus `lock_connections` on a
worker, plus 2 for the audit writer on a worker, plus one `LISTEN` connection for each role
that follows events (api, s3, dav, mcp, worker), plus the replica pool when set. Add the catalog
pool once. A PgBouncer in front of a shard counts each node's pools as clients.

## Workers

A worker runs one runtime per shard in `worker.shards` (every configured shard when empty):
the shard's job runner, every registered singleton (the trash purge, the webhook dispatcher,
upload expiry, …) and the audit chain writer. Advisory locks live in each shard's database, so
singletons keep their names and **each shard elects its own holder**: with two shards there is
one `trash.purge` holder for `s0` and one for `s1`, possibly on different nodes. Killing a
holder releases only the locks of the shards it held; another worker serving that shard takes
over at its next poll (the lock session ends at once on a clean exit, within about 20 s after a
crash, as before).

The runtimes are independent. A shard whose database is down fails its own claims and ticks,
which are retried at `jobs.poll_interval_ms`, while the other shards keep running. Splitting
`worker.shards` across deployments isolates a busy shard's jobs.

The IPFS heartbeat and the job-queue gauges (`rustdrive_jobs_*`) come from the first shard the
worker serves; `rustdrive_singleton_held` has no `shard` label yet, so on a node serving
several shards it reports the last shard to change a task's state.

## Routing and events

With more than one shard, nodes route through the catalog: an organization resolves on the shard
its placement names (cached 30 s, refreshed at once by the catalog's `rustdrive_placements`
notifications). An organization without a placement gets 503 `shard_unavailable` until
placement at first request lands (`rustdrive admin catalog` back-fills placements from the shards meanwhile).

Events stay inside a shard. A grant removed on `s1` wakes `s1`'s bus on every node, and each
node's decision cache for `s1` drops the tenant's entries, so another node refuses the revoked
access within 2 s. The change stream of a tenant runs on its shard's hub; when the catalog moves
the tenant to another shard, every node ends that tenant's open streams, and clients reconnect
(with `Last-Event-ID`) to the new shard. A node that loses the catalog's notifications keeps the
open streams until its cache entry expires (30 s) and re-reads placements.

Credential revocations (access keys, app passwords) are followed on the first shard, where
tenant-less keys are looked up until routing keys resolve them through the catalog.

## Replicas

Each shard may have a replica (`database.shards.<id>.replica_url`): read transactions of that
shard's tenants go to it when it has caught up, else to the primary. Read-your-writes tokens
carry one WAL position, so a node mounts the token layer only when at most one of its shards has
a replica; with replicas on several shards it logs a warning and reads from the primaries until
per-shard tokens land.

## Readiness

| Node | Probes that gate `/readyz` | Reported only |
| --- | --- | --- |
| one shard | `database` | — |
| several shards | `catalog`, `shards` | `shard:<id>` for each shard |

- `shard:<id>` fails while the shard is unreachable or behind this binary's schema. It never
  makes the node unready: `/readyz` stays 200 and lists it under `degraded`, and only that
  shard's tenants get 503 `shard_unavailable` (with `Retry-After`).
- `shards` fails when no shard is usable; it passes as soon as one shard answers.
- `catalog` fails while the catalog is unreachable or behind: `/readyz` answers 503 naming it.
- A shard check cut off by `api.probe_timeout_ms` counts as failed.

`rustdrive_shard_ready{shard}` is 1 while a shard's last check passed; `rustdrive_catalog_ready`
is 1 while the catalog's did (nodes with several shards only).

### Fail-fast

Between checks, three connection failures on one shard open a 5 s window in which that shard's
transactions fail at once with `shard_unavailable` instead of waiting for the pool's acquire
timeout; after the window the next transaction tries the shard again. A shard that is down
therefore costs its tenants fast 503s and leaves the other shards' requests untouched.

## Migrations

`rustdrive migrate` migrates the catalog, then every configured shard (up to four at once, each
under its own migration lock), and prints one line per database:

```text
catalog: schema is current; nothing applied
shard s0: schema is current; nothing applied
shard s1: applied [1, 2, …]
```

A failure on one database does not stop the others; the command then exits non-zero naming each
failed database. Running it again applies nothing. In the single-database form the catalog is
migrated into `s0`'s database (schema `rustdrive_catalog`).

At startup (`rustdrive serve`) a node refuses to start only when **every** shard is behind the
schema; a shard behind while others are current is logged and stays unavailable until migrated.
`serve --migrate-on-start` migrates everything first, as `rustdrive migrate` does, and refuses to start if
any database fails.
