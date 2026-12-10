# Scaling and failover

How Rustdrive runs on several nodes: which roles scale out, what one node may and may not keep
to itself, how singleton tasks fail over, and the optional read replica with its consistency
tokens. Configuration keys are in [../operations.md](../operations.md); the chart in
[helm.md](helm.md); load and chaos testing in [chaos.md](chaos.md).

## Topology

Every node runs the same binary with `serve --role <roles>`. The reference deployment
(`deploy/helm/rustdrive/ci/reference.yaml`) is:

| Role | Nodes | Scales by |
| --- | --- | --- |
| `api` | 3 | Requests; stateless, behind any load balancer, no session affinity |
| `worker` | 2 | Job slots (`jobs.concurrency` per node, cluster-wide caps per kind); one leader per singleton |
| `s3`, `dav`, `mcp`, `sites` | 1 or more each, when enabled | Requests; stateless like `api` |
| `hooks` | 1 or more | Hook runs; no database, no keys, no egress (phase 5, phase-7 S16) |

They share one PostgreSQL primary (optionally with a streaming replica, below), one object
store, one KMS, Pyloros and, with phase 6, IPFS Cluster.

```text
            clients
               |
         load balancer -----------------------------.
        /      |      \                              |
     api      api      api   s3/dav/mcp/sites   (hooks role, reached only by api and worker)
        \      |      /           |
         +-----+-----+------------+---------- worker  worker
               |                                  |       |
     PostgreSQL primary ---(streaming)---> replica (optional; api reads only)
               |
     object store (RustFS / S3), KMS (Vault), Pyloros, IPFS Cluster
```

### What a node keeps to itself

Nothing another node needs. Any node may serve any request:

- **Uploads.** A resumable (tus) upload's offset, parts and staging objects live in PostgreSQL
  and the object store. The next chunk may go to any API node, which reads the offset from the
  database; `crates/bin/rustdrive/tests/resumable_5gb.rs` uploads 5 GB, kills the node mid-chunk
  and continues on another.
- **Sessions.** There are none: every request carries its bearer token, access key or app
  password. Page tokens are signed with `api.signing_key`, which every node shares.
- **Caches.** The only cache is the ReBAC decision cache. Each node drops affected entries when
  an event commits on any node (the `rustdrive_events` `NOTIFY` bus), within 2 seconds
  ([../authz.md](../authz.md#decision-cache)). There is no metadata cache.
  `crates/bin/rustdrive/tests/revocation_under_load.rs` revokes a grant through one API node
  while listing load runs on two, over a live Pyloros: the other node refuses the grantee within
  2 seconds, and the load meets no 5xx.
- **Change streams.** `GET /v1/changes/watch` resumes on another node with `Last-Event-ID`.
- **WebDAV locks and S3 multipart uploads** are rows, so any `dav` or `s3` node continues them.

## Singleton tasks and failover

Periodic tasks that must run on one node at a time (trash purge, upload expiry, the audit
writer, which also signs checkpoints, the webhook dispatcher, blob GC, reconciliation, audit
verification and the rest listed in [../operations.md](../operations.md#background-jobs)) are
registered on every worker. Each runs on the worker that holds its PostgreSQL session-level
advisory lock; the others stand by. There is no other leader election and no lease table.

- **Takeover within 30 seconds.** A standby retries the lock every 10 seconds, whatever the
  task's interval. The holder checks every 10 seconds that it still holds the lock and stops at
  its next safe point when it does not. The lock session sets short TCP keepalives (5 s idle,
  5 s interval, 3 probes) and a 20 s TCP user timeout, so PostgreSQL ends the session of a holder
  that vanished (power loss, partition) and frees its locks within about 20 seconds.
- **A clean stop** releases every lock at once, so a standby takes over at its next retry.
- **Connections.** Locks are held on their own pool (`database.lock_connections`, default 32):
  each lock a worker holds keeps one connection checked out for as long as it leads, apart from
  the work pool (`database.max_connections`). A worker refuses to start when the lock pool is
  smaller than its registered singletons + 4 (departed purge, replication janitor, audit
  writer, one spare).
- **Which node leads.** `rustdrive_singleton_held{task,shard}` is 1 on the holder and 0 elsewhere.
  The sum over nodes should be 1 for every task and shard; the alerts in `deploy/alerts/rules.yaml` fire when it
  is 0 for a minute or above 1.
- **The audit chain cannot fork.** Its primary key and link trigger reject an append that does
  not follow the stored head, so two writers that both believe they lead conflict instead of
  forking; nothing is lost, and the loser's entries stay queued.

### Jobs

Workers claim jobs with `FOR UPDATE SKIP LOCKED` and a lease (`jobs.lease_seconds`, 60) renewed
every third of the lease. When a worker dies, its job is claimable again once the lease expires
and runs on another worker; handlers are idempotent. Caps per kind hold across the cluster.
Dead-lettered jobs are listed and requeued through `GET /v1/admin/jobs` and
`POST /v1/admin/jobs/{jobId}/requeue` (permission `drive.admin.jobs`) on any API node; a member
gets 403. `crates/bin/rustdrive/tests/jobs_nodes.rs` checks this across processes: a worker
killed with `SIGKILL` mid-job, the job claimed by another worker no earlier than the dead
worker's lease end; a worker killed after its effect committed and before it acknowledged the job
(the effect and the acknowledgement are separate transactions), the job rerun after the lease
without applying the effect a second time; and a job whose attempts all fail dead-lettered,
listed and requeued on another API node.

### Rolling restarts

On a stop signal a node turns `/readyz` to 503, keeps serving for
`shutdown.readiness_grace_seconds` so the load balancer stops routing to it, then stops
accepting, ends change streams (clients reconnect elsewhere) and drains in-flight requests for at
most `shutdown.drain_seconds`. A worker claims nothing more, finishes or abandons its jobs within
the drain and releases its locks. Restart API nodes one at a time, with a readiness probe on
`/readyz`, and no request fails.

### PostgreSQL failover

Rustdrive does not fail PostgreSQL over itself; use your platform's mechanism (a managed
service, Patroni, CloudNativePG) behind a stable address for `database.url`. During the switch
requests answer 503 `unavailable` and jobs retry; the lazy pools reconnect when the address
answers again. Singleton locks and `LISTEN` sessions end with the old primary: standbys take the
locks on the new one within their 10-second retry, and each process re-reads the event log from
its last position, so no change notification is lost.

### Connection poolers

The reference topology has no PgBouncer. Singleton locks, job-kind caps and the event bus use
session-level advisory locks and `LISTEN`, and sqlx prepares statements, so a pooler in front of
the primary must run in **session** mode. Size PostgreSQL's `max_connections` for every node's
`database.max_connections`, plus `database.lock_connections` on workers, plus the replica pool's
connections on the replica.

## Read replicas

Optional and off by default. With `database.replica_url` set, the `api` role reads folder
listings and metadata from a streaming replica:

| Reads from the replica | Always on the primary |
| --- | --- |
| `GET /v1/files/{fileId}` (with `fields=metadata` too), `GET /v1/files?parentId=...` (live or trashed children), `GET /v1/trash`, `GET /v1/shared-with-me`, `GET /v1/files/{fileId}/metadata/{namespace}` | Every write; every authorization check (the decision is made before the read, through the authorization port); search (`GET /v1/files?q=...`); versions; everything served by `s3`, `dav`, `mcp`, `sites` and `worker` (except `audit.verify`'s chain reads, below); any read after the request's own write |

The worker's `audit.verify` singleton also reads the audit chains on the replica when `database.replica_url` is set. A run that passes there stands; a failure or an error there is checked again on the primary, so replication lag never raises an audit alert ([periodic verification](../audit.md#periodic-verification)).

Replica sessions are read-only (`default_transaction_read_only`), and the replica is a hot
standby, so a write sent there by mistake fails rather than diverging. A replica that cannot be
reached (within 1 second for a connection) is skipped: the read goes to the primary, a warning is
logged, and reads skip the replica for the next 5 seconds before trying it again.

### Consistency tokens

Replicas lag. So that a client sees its own writes, the API hands it a token
(docs: [../api/conventions.md](../api/conventions.md#consistency-tokens)):

1. A response to a request that committed carries `X-Rustdrive-Consistency: e<epoch>:<lsn>`:
   the tenant's placement epoch (phase 8; it grows when the tenant moves shard) and the
   primary's WAL position (`pg_current_wal_insert_lsn()`) after the commit. So do change-feed
   pages and start cursors, and the live change stream sends it as a `: consistency <token>`
   comment before each batch: clients reload listings when the feed shows a change, and the
   reload must see it.
2. The client sends the latest token it received, ordered by epoch then position, exactly as
   received, on its next requests. The web app keeps one per tab; the Rust client crate one per
   `Client` and its clones.
3. A `GET` or `HEAD` with a token reads the replica once `pg_last_wal_replay_lsn()` has reached
   it. It checks every 20 ms for up to `database.replica_max_wait_ms` (200 by default), then reads
   the primary. Within one request it waits at most once: once the replica could not serve a read,
   the request's other reads go to the primary. A connection is held for each check only, never
   across the wait, so tokens far ahead (any client may send one) cost polling, not connections.
4. A read without a token reads the replica as it is (eventual consistency). Other methods, a
   malformed token and a token whose epoch is not the tenant's current one (issued before a
   move) read the primary. A token without an epoch (the phase-7 form) is epoch 1. A token of
   another placement counts its request's first read in
   `rustdrive_replica_reads_total{target="primary"}`, as a read the replica could not serve.
   The token's position comes from the primary of the tenant's own shard; a node whose router
   serves several shards over one position source mounts no token layer (every read on the
   primary) until each shard has its own.

Without `database.replica_url` no token is sent and every read runs on the primary, exactly as
before.

Things to know:

- **Lag shows to clients without a token.** A second device, or a new tab, lists from the replica
  as it is, up to the replication lag behind, until it follows the change feed. Data the user
  could read a moment ago can stay in a listing, the trash or shared-with-me for that long (a
  child just moved out of the folder, a share just revoked, a node just trashed), with its name,
  size and type; labels and content are read from the primary. Access to the folder or file asked
  for is always decided on the primary.
- **Quarantine holds on the replica.** An upload waiting for its virus scan is marked quarantined
  in the transaction that creates it, and the replica replays whole transactions, so it is never
  listed there either (decision B9).
- **Lag costs latency, not correctness.** When the lag is longer than `replica_max_wait_ms`,
  token-carrying reads wait that long and then use the primary. Watch the replay lag
  (`pg_stat_replication.replay_lag` on the primary) and `rustdrive_replica_reads_total{target,shard}`,
  which counts only the reads that may use the replica (listings and metadata reads on the `api`
  role, before the request's own write), by where they ran: a rising `primary` share means the
  replica cannot keep up, or its pool is too small.
- **Busy or unreachable.** A read that finds every replica connection in use for a second reads
  the primary; the replica stays in use. A replica that cannot be reached is skipped for 5
  seconds.
- **Tokens are cluster-wide.** A token is the database cluster's WAL position, shared by all
  tenants: a client that watches it grow learns roughly how much the whole installation writes,
  not what. Rustdrive accepts this; run a database cluster per tenant if it matters to you.
- **A server that is not in recovery** (a promoted replica, or `replica_url` pointing at a
  primary) reports no replay position. It still serves reads without a token, but is never taken
  as caught up with one, so token-carrying reads wait and use the primary. Point `replica_url` at
  a real standby again after a failover.
- **Conflicts with recovery.** A long read on a hot standby can be cancelled when replay needs to
  remove rows it sees (`canceling statement due to conflict with recovery`); the request answers
  500. Listings are short; if it happens, raise `max_standby_streaming_delay` or enable
  `hot_standby_feedback` on the replica. Replaying schema changes (`rustdrive migrate`) takes
  exclusive locks that end conflicting replica sessions too; expect a few failed listings while a
  migration replays, or migrate in a quiet period.
- **Sizing.** The replica pool has `database.max_connections` connections per API node and opens
  them only when used. Give the replica a `max_connections` at least the primary's (a hot
  standby requires it).
- **One replica URL.** Point it at one standby or at a load balancer over several. Tokens are
  checked on the connection that serves the read, so standbys at different positions are fine.

Measure first: the load target (p99 listing under 150 ms) is met on the primary alone in the
reference deployment; the replica is a lever for read-heavy installations, not a requirement.

### Trying it locally

`deploy/compose.replica.yaml` runs a primary and a replica that applies WAL two seconds late
(`recovery_min_apply_delay = 2s`), as its own Compose project beside the dev stack:

```sh
docker compose -p rustdrive-replica -f deploy/compose.replica.yaml up -d --wait
export RUSTDRIVE_TEST_REPLICA_PRIMARY_URL=postgres://rustdrive:rustdrive@127.0.0.1:25442/rustdrive
export RUSTDRIVE_TEST_REPLICA_URL=postgres://rustdrive:rustdrive@127.0.0.1:25443/rustdrive
export RUSTDRIVE_CONFORMANCE_ENDPOINT=http://127.0.0.1:29000   # the dev stack's RustFS
cargo test -p rustdrive-postgres --test replica_reads
cargo test -p rustdrive --test replica_reads
docker compose -p rustdrive-replica -f deploy/compose.replica.yaml down -v
```

CI runs both suites against this stack in `.github/workflows/replica.yml`, by name and with the
variables required, so a test that would skip fails instead. The kind test cluster
(`deploy/kind/postgres.yaml`) has the same delayed replica.

## Two shards

Phase 8 spreads tenants over several PostgreSQL clusters ([sharding/README.md](sharding/README.md)):
each tenant lives on one shard, and a catalog database says which. Everything above holds per
shard: each shard has its own primary, optional replica, singleton leaders, job queue and event
bus, and each node serves every configured shard. The reference topology of the phase-8 gate is
two shards and a small catalog:

```text
            api x3, worker x2 (every node serves s0 and s1; the catalog routes tenants)
               |                         |                          |
     catalog (small instance,    shard s0 primary            shard s1 primary
     or a second database        ---(streaming)---> replica  (replica optional)
     on s0's server)
               |
     object store (RustFS / S3), KMS (Vault), Pyloros, IPFS Cluster: shared by both shards
```

The chart renders it from `database.catalog` and `database.shards` ([helm.md](helm.md#shards),
`ci/two-shards.yaml`). Sizing:

| Part | Size | Why |
| --- | --- | --- |
| Each shard's primary | As the phase-7 primary, for its share of the tenants | Tenants do not span shards, so a shard carries the load of its own tenants only. Place tenants by weight (`rustdrive admin shard set <id> --weight`) when the servers differ |
| Each shard's connections | Pods × `database.shards.<id>.max_connections` (24 by default), plus about 20 singleton-lock connections per worker (`lock_connections` is the pool's cap, not what it holds), plus the migrate Job | Every node opens a pool to every shard it serves. Five pods need about 165 connections per shard at the defaults; lower `max_connections` per shard on small servers |
| The catalog | 1 vCPU, 1 GiB, a few GB of disk; pods × `database.catalog.max_connections` (8) | Placements, routing keys, shards, moves, rate limits and IPFS heartbeats: small rows, read through a 30 s cache. A second database on shard s0's server is enough for small installations (open question 2); its own instance keeps the catalog up while s0 is down |
| Replicas | Optional per shard (`replicaUrl`) | As [Read replicas](#read-replicas), per shard; a shard without one reads from its primary |
| Object store, KMS, Pyloros | Unchanged | Shared by every shard; blob keys stay `t/{short_id}/…`, so a tenant move copies rows, not objects |

A shard that is down affects its own tenants only: they get 503 `shard_unavailable` with
`Retry-After`, while every node stays ready as long as the catalog and one shard answer
(`/readyz`, [sharding/runtime.md](sharding/runtime.md)). Size each shard so that it alone can
take a moved tenant: a fenced move pauses the tenant's writes for its copy
([sharding/moves.md](sharding/moves.md)).

### On kind

The nightly kind cluster (`deploy/kind`, `scripts/kind_up.sh`) runs the same shape in a small
size, to fit a 16 GB runner: shard s0 on `postgres` (primary and its delayed replica) with the
catalog as the second database `rustdrive_catalog` on the same server, and shard s1 on
`postgres-s1` (a primary alone, 768 MiB limit). Every pod's pools are 16 connections per shard
and 4 to the catalog (`deploy/kind/helm/values.yaml`), so each server's 200 connections take
five pods, the workers' singleton locks and the setup Job. The catalog-init Job
(`deploy/kind/catalog-init.yaml`) migrates the three databases, runs `rustdrive admin catalog
init`, adds s1 with `rustdrive admin shard add`, and pre-places one organization on each shard;
the smoke test (`deploy/kind/smoke.sh`) uploads and downloads as a member of each and checks
with `rustdrive admin tenant show` that each is active on its shard. The chaos run adds two
phase-8 scenarios, `shard_down` and `move_under_load` ([chaos.md](chaos.md#phase-8-shards)).

### Online moves between shards

An online tenant move (phase 9; [sharding/online-moves.md](sharding/online-moves.md)) streams the
tenant's rows from the source shard's server to the destination's with PostgreSQL logical
replication, so the tenant is fenced for seconds instead of for its whole copy. The servers then
talk to each other: the destination's subscription connects to the source's primary. Before
the first online move, every shard server that may be a source or destination needs (decisions
L12, L13, L19; the full table is in
[online-moves.md](sharding/online-moves.md#prerequisites)):

| Item | Where | Notes |
| --- | --- | --- |
| PostgreSQL 16 or later | every shard | 17 is pinned in compose, CI and kind |
| `wal_level = logical` | every source | A restart. Managed offerings have their own switch (for example `rds.logical_replication = 1`) |
| `max_replication_slots`, `max_wal_senders` ≥ 16 | every source | One slot and sender for the move plus one per table-sync worker (`max_sync_workers_per_subscription`), beside the physical replicas' senders. A hot standby needs `max_wal_senders` at least its primary's |
| `max_slot_wal_keep_size` positive | every source | Bounds the WAL a stalled subscriber can pin (the probe refuses `-1` and `0`); budget the disk for it on top of the usual peak |
| `max_logical_replication_workers`, `max_worker_processes` | every destination | The subscription's apply worker plus its table-sync workers |
| Role `rustdrive_replication` (`LOGIN REPLICATION`, no other attribute) | every source | Create it before `rustdrive migrate` (migration 1204 grants it `SELECT` on the published tables), or run `SELECT rustdrive_grant_replication();` afterwards |
| `hostssl <db> rustdrive_replication <peer shard CIDR> scram-sha-256` first in `pg_hba.conf` | every source | And nothing else admitting the role: a `hostnossl … reject` line before any broader `host` rule |
| TLS on the server, and the CA of each source's certificate on every destination server | all | The `replication_url` uses `sslmode=verify-full` with `sslrootcert` naming the CA file on the destination server, where the subscription runs |
| Port 5432 open between the shard servers | network | A firewall rule or NetworkPolicy from each shard server to the others; nothing else needs to reach out of a database server. In production also restrict ingress: only the peer shard servers' addresses may reach 5432 as `rustdrive_replication` (the `pg_hba.conf` CIDR above, and an ingress rule where the network allows it) |
| `replicationUrlSecret` per source shard, `moveAdminUrlSecret` where the shard's `url` cannot create publications and subscriptions | chart | Worker pods only ([helm.md](helm.md#online-moves)) |

`rustdrive admin shard check-replication <from> <to>`, run in a worker pod, checks every item it
can reach and exits 0 when an online move from `<from>` to `<to>` is possible; run it both ways
for each pair. Concurrent online moves are limited to one per source and one per destination
shard (`move.online.max_per_source_shard`, `max_per_destination_shard`): each walsender decodes
the source's whole WAL. Without these prerequisites `--mode auto` moves tenants fenced.

On kind (task 8.2, L19) both primaries run with `wal_level = logical`, 16 slots and senders,
`max_slot_wal_keep_size = 1GB` and TLS, with a server certificate `scripts/kind_up.sh` issues
from a test CA it generates once (Secret `postgres-tls`, mounted at `/etc/postgresql/tls` on
every PostgreSQL pod; the delayed replica serves TLS and runs as many senders too). Before the
catalog-init Job migrates the shards, `kind_up.sh` creates `rustdrive_replication` on both
primaries and puts its `pg_hba.conf` lines first (TLS from kind's pod network `10.244.0.0/16`,
everything else refused), then checks the settings. `deploy/kind/postgres-peers.yaml` is the
NetworkPolicy: the primaries' egress is each other on 5432 and cluster DNS, nothing else (inbound
traffic to the servers is unchanged). kind is looser than production here: pod IPs change on every
restart, so `pg_hba.conf` admits the role from the whole pod network and no ingress rule limits
5432 to the peer; any pod may try the role, and its password and TLS still guard it. Both shards' `replication_url` (Secrets
`rustdrive-replication-s0` and `-s1`, `sslmode=verify-full`) go to the worker pods; the
move-admin connection is each shard's `url`. The smoke test checks each primary reaches the
other with its replication URL over verified TLS and is refused without TLS, that the policy
holds (the replica reaches RustFS, shard s1's primary does not), and runs `rustdrive admin shard
check-replication` s0 → s1 and s1 → s0 in a worker pod.
