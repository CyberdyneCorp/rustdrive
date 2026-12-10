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
| Lock pool (worker) | `database.shards.<id>.lock_connections` | must fit the registered singletons + 4 (departed purge, replication janitor, audit writer, one spare) |
| Audit chain writer | its `audit_url` (else `url`) | singleton `audit.writer` on the shard's lock pool |
| Departed purge (worker) | one | singleton `tenants.departed_purge` on the shard's lock pool ([moves.md](moves.md)) |
| Mover audit pool (worker) | 4 connections on its `audit_url` (else `url`) | a move writes the destination's audit rows through it; its other statements use the primary pool |
| Replica | optional `replica_url` | see [Replicas](#replicas) |
| Event bus | one `LISTEN` connection | wakes that shard's subscribers only |
| Decision cache and its invalidator | one | follows the shard's event bus |
| Change-stream hub | one | `GET /v1/changes/watch` opens on the tenant's shard |
| Job runner and singletons | one (worker) | claims jobs from the shard's queue |

The catalog has its own pool (`database.catalog.max_connections`) on nodes with more than one
shard. A worker on such a node also opens a 2-connection lock pool on the catalog for the
installation-wide singleton `tenants.mover`.

### Connection budget

Per process, add up for every shard it opens: `max_connections`, plus the replica pool when
set, plus 4 for the mover on a worker, plus one `LISTEN` connection (the event bus, shared by
every role of the process), plus one short-lived connection while a readiness check runs; and
for every shard a worker serves, `lock_connections` plus 2 for the audit writer. Add the catalog
pool (`database.catalog.max_connections`) once, whatever the number of shards (every shard's
ports share it), and on a worker with more than one shard the catalog lock pool (2). A worker
logs this total at start (`connections`). A PgBouncer in front of a shard counts each node's
pools as clients.

## Workers

A worker runs one runtime per shard in `worker.shards` (every configured shard when empty):
the shard's job runner, every registered singleton (the trash purge, the webhook dispatcher,
upload expiry, …), the audit chain writer and the departed purge (`tenants.departed_purge`). Advisory locks live in each shard's database, so
singletons keep their names and **each shard elects its own holder**: with two shards there is
one `trash.purge` holder for `s0` and one for `s1`, possibly on different nodes. Killing a
holder releases only the locks of the shards it held; another worker serving that shard takes
over at its next poll (the lock session ends at once on a clean exit, within about 20 s after a
crash, as before).

The runtimes are independent. A shard whose database is down fails its own claims and ticks,
which are retried at `jobs.poll_interval_ms`, while the other shards keep running. Splitting
`worker.shards` across deployments isolates a busy shard's jobs.

With more than one shard, every worker also runs the installation's one `tenants.mover` on the
catalog's lock (its advisory lock lives in the catalog's database): one holder for the whole
installation drives the recorded moves ([moves.md](moves.md)).

The job-queue gauges and counters (`rustdrive_jobs_*`) and `rustdrive_singleton_held` carry a
`shard` label for each shard the worker serves (`s0` in the single-database form);
`tenants.mover` reports without one. The IPFS heartbeat comes from the first shard the worker
serves.

## Routing and events

With more than one shard, nodes route through the catalog: an organization resolves on the shard
its placement names (cached 30 s, refreshed at once by the catalog's `rustdrive_placements`
notifications), to the placement's tenant, through that tenant's own transactions (the shard's
readiness and residency gates). An organization without a placement is placed and provisioned
through the catalog ([README.md](README.md#placing-new-tenants)); a shard that does not hold
the placed tenant refuses it (`tenant_not_here`, then 503 `shard_unavailable`) and nothing is
created there. `rustdrive admin catalog init` back-fills the placements of an installation that
predates the catalog.

Events stay inside a shard. A grant removed on `s1` wakes `s1`'s bus on every node, and each
node's decision cache for `s1` drops the tenant's entries, so another node refuses the revoked
access within 2 s. The change stream of a tenant runs on its shard's hub; when the catalog moves
the tenant to another shard, every node ends that tenant's open streams, and clients reconnect
(with `Last-Event-ID`) to the new shard. A stream starts listening for the cut-over before it
opens, so a move while it opens is not missed. A node that loses the catalog's notifications
(its listener reconnecting) does not end streams on its own: such a stream ends at its next
poll read, which the old shard's tenant gate refuses once the tenant has left.

Credential revocations (access keys, app passwords) are followed on every served shard's bus: a
key ID is routed to its shard through the catalog's routing keys, and its revocation is an
event of that shard, so each shard has its own follower clearing the node's cache.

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

A shard check runs on a connection of its own, outside the request pool (one short-lived
connection per shard per check; `shards` and `shard:<id>` of one round share it), so a request
pool with no free connection never reads as a shard that is down. Only a conclusive answer
changes whether a shard's tenants are served: the schema is current (served), behind (refused),
or the database refused or failed the check (refused). A check cut off by
`api.probe_timeout_ms`, or turned away because the server is out of connection slots, fails the
probe but leaves the shard's tenants as they were: load never makes a shard refuse its tenants.
At startup the schema check sets each reachable shard's state before the first request.

### Shard identity

Every pool a node opens on a shard's database (requests, singleton locks, the audit chain
writer) checks the database's identity (`schema_meta.shard_id` and `installation_id`, written by
`rustdrive admin catalog init` or `shard add`) on each new connection, and the shard's check
above checks it first on its own connection. A database that is another shard's, or that
claimed no identity, is refused (the probe fails, it is logged as `shard identity mismatch:
expected shard s1 of installation …, found shard s0 of installation …`, and the shard's tenants
get 503 `shard_unavailable`); nothing of theirs is read or written there, and no singleton runs
there. The check after the database is right (or the URL fixed and the node restarted) serves
the shard again.

At startup a node reads the installation ID from the catalog, after the catalog's schema check
(or migration, with `serve --migrate`), and checks:

| Catalog at startup | Single-database form (`database.url`) | Shard form (`database.shards.<id>`, one shard or several) |
| --- | --- | --- |
| Holds the installation ID (`catalog init` ran) | shard ID `s0` and installation | shard ID and installation |
| Has none yet, or cannot be read | shard ID `s0`, or no identity at all | shard ID only |

A single database upgraded from phase 7 therefore keeps serving before `catalog init` (step 1
of the [migration plan](README.md)) while it claims no identity; one that claims another shard
(a URL pointing at a shard's database by mistake) is refused in every case, so no node ever
serves another shard's database. Nodes started before `catalog init` begin checking the
installation once restarted. The shard form always checks shard IDs, so run `catalog init`
(and `shard add` for each new shard) before moving to it; a catalog unreachable at startup only
drops the installation from the check until the next restart.

`rustdrive_shard_ready{shard}` is 1 while a shard's last conclusive check passed;
`rustdrive_catalog_ready` is 1 while the catalog's check passes (nodes with several shards only).

### Fail-fast

Connection failures of a shard's transactions answer 503 `shard_unavailable`. The fail-fast
window (three consecutive connection failures make the shard's transactions fail at once for
5 s, T23) is the tenant router's.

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
