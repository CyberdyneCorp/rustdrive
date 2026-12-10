# Routing, routing keys, the gate and the isolation tests

How a request finds its tenant's shard, how entry points without a tenant find it, what each
shard checks on its own, and the tests that prove a request of one tenant never touches another
tenant's shard. Topology and configuration are in [README.md](README.md); the decisions are T4–T7
and T24 of the [phase-8 design](../../../openspec/changes/phase-8-tenant-sharding/design.md).

## One router point

`TenantRouter` (`crates/application/src/tenancy/router.rs`) is the only code that maps a tenant
to a database. Every PostgreSQL-backed port (unit of work, authorization reads, audit log,
search, rate limiter, relationship outbox) is built once per shard (`ShardServices`); the
router hands a request the services of its tenant's shard (`TenantServices`), whose unit of
work is bound to the tenant at its placement epoch.

```text
request ── authenticate ──► RequestContext { tenant, … }
        ── TenantRouter::services(tenant)
             ├─ DirectoryCache (moka, 30 s, ≤ 100 000 tenants)
             │    └─ miss: catalog tenant_placements → shard, epoch
             └─ ShardServices::for_tenant(tenant, epoch) → TenantServices
        ── use case (unchanged): every begin() runs on that shard, for that tenant
```

- The HTTP, S3, WebDAV, MCP and sites states hold the router, not a `Services`: an interface
  path that skips routing does not compile.
- A tenant with no placement, or placed on a shard this node does not serve, gets 503
  `shard_unavailable` with `Retry-After`. A catalog outage with the placement still cached keeps
  serving from the cache (a stale entry is safe because of the gate below).
- The cache drops a tenant's entry when the catalog's `rustdrive_placements` notification
  names it, and drops everything after a listener reconnect.
- Single-database installations (only `database.url`) run one shard, `s0`, and every tenant is
  routed to it without a catalog lookup.

## Routing keys

Entry points that start without a tenant look their key up in the catalog's `routing_keys`
first, then ask the key's tenant's shard, which re-checks the key itself:

| Kind | Key | Entry points |
| --- | --- | --- |
| `share_link` | SHA-256 of the link token, 64 lower-case hex digits | `/v1/s/{token}` and `/v1/s/{token}/content` |
| `file_request` | SHA-256 of the request token, hex | `/v1/r/{token}` and `/v1/r/{token}/uploads` |
| `access_key` | the access key ID | S3 signatures, WebDAV app passwords |
| `site_slug` | the live slug | sites served by host |

- The catalog holds only hashes, key IDs and slugs, never a token or a secret.
- Creating a link, request, key or site reserves its key before the shard commits the row; a
  failed commit releases it, and the hourly catalog singleton `catalog.routes_reconcile`
  deletes reservations whose shard row is still missing after an hour and restores missing
  ones. The catalog is the uniqueness authority for site slugs: a slug held by a tenant on
  `s0` is a conflict for a tenant on `s1`.
- An unknown, revoked or stale key gets exactly the 404 (and the rate limit) an unknown key gets
  on a single database: a key the catalog does not know is refused before any shard is asked,
  and a known key whose shard row is revoked or gone is refused by the shard.
- Confirmation tokens are not routed: their callers are authenticated, so the tenant is known.

A single-shard router answers every key with its shard, which re-checks it.

## The gate

Placements are a routing hint; each shard decides for itself whether a transaction for a tenant
may run there (decision T5; residency states and outcomes are in
[README.md](README.md#what-each-shard-enforces)). The tenant-bound unit of work calls `rustdrive_enter_tenant(tenant, epoch)` right after `BEGIN`:

- `active` here: the transaction runs, with `rustdrive.tenant` set for it.
- `fenced` (the tenant is moving away): reads run, the first write fails with 503
  `tenant_moving`.
- `importing`, `departed`, unknown here, or an older epoch: refused (`tenant_not_here`). The
  router drops the cached placement, re-reads the catalog and retries the transaction once on
  the shard it names; nothing was written, so the retry is safe. If that also fails, the client
  gets 503 `shard_unavailable`.

So a stale cache, a wrong placement or a mis-wired route can at worst produce a 503, never a
read or write of a tenant on a shard that does not own it. Each shard pool also checks the
database's identity (`schema_meta.shard_id`, `installation_id`) against its configuration and
never routes to a database that is another shard.

## The isolation tests

`crates/client/tests/tenant_isolation` calls every operation of `openapi/rustdrive.json` as two
outsiders with tenant A's IDs and checks every answer: 404, a 400 refusal for inputs bound to A,
or a success that carries nothing of A's; afterwards A's state must be unchanged. A new endpoint
without a sweep case fails the test. It runs on three stacks:

| Stack | Test | Needs |
| --- | --- | --- |
| In-memory fakes | `every_operation_is_isolated_on_the_fakes` | nothing |
| One PostgreSQL database | `every_operation_is_isolated_on_postgres` | `RUSTDRIVE_TEST_DATABASE_URL` |
| Two shards and a catalog (`sharded.rs`) | `sharded::every_operation_is_isolated_across_shards` | `RUSTDRIVE_TEST_DATABASE_URL` |

`RUSTDRIVE_TEST_DATABASE_URL` must name a role that may create databases; each test creates
fresh databases and drops them afterwards. Without it the PostgreSQL tests skip, unless
`RUSTDRIVE_REQUIRE_DATABASE` is set (CI sets it), which fails them instead.

```sh
RUSTDRIVE_TEST_DATABASE_URL=postgres://rustdrive:rustdrive@127.0.0.1:15433/rustdrive \
  cargo test -p rustdrive-client --test tenant_isolation
```

### The two-shard stack

Three fresh databases: shards `s0` and `s1`, each fully migrated with its identity claimed, and
a catalog with both shards registered. Tenant A (Alice, an admin, and Mallory) is provisioned on
`s0`, tenant B (an admin whose subject is also `alice`) on `s1`, and the catalog places them
there. The API is served through a `TenantRouter` over both shards with the catalog behind the
placement cache. Each shard has the real repositories, authorization, audit log and search, and
an event bus whose `LISTEN` connection is open before the sweep starts; blobs and the KMS are
shared fakes (they are not sharded). No worker runs.

The outsider sweep needs B's own personal drive, which exists only on `s1`, so a passing sweep
also shows that B's requests reached `s1`.

Besides what its users create through the API, tenant A gets a row in every table a tenant move
copies (`crates/adapters/postgres/tests/moves_support/every_kind.sql`, the move tests' seed)
before its audit log is chained with a checkpoint every five entries, so that a sweep-seeded
tenant is copied with every kind of row. The sweep itself probes only the IDs and markers of
what A's users created through the API, not these SQL rows. `copy.rs` seeds the same tenant
and copies it from `s0` to `s1` with the
production mover and roles: every table of the manifest arrives with the source's row count and
checksum, the audit chain with the same head, and A's next event on `s1` is numbered past every
copied one.

### The routing probe

The sweep alone cannot see a routing bug: a request of tenant B sent to `s0` still filters by
B's tenant ID, so it mostly answers as if B had no data. The probe closes that gap. In test
builds (the `testing` feature of `rustdrive-postgres`) a shard's pool can be built with
`Database::connect_lazy_counted`, which counts every connection the pool hands out
(`PgPoolOptions::before_acquire` for a reused connection, `after_connect` for a newly opened
one). It builds the pool with the same `pool_options` as `Database::connect_lazy`, so the
counted pool keeps the production connect checks; its counting hook runs after them. While
B's admin runs the whole sweep, `s0`'s pools must hand out **zero** connections.

- It counts acquisitions rather than statements: no statement runs without a connection, so
  zero acquisitions proves zero statements, whatever their text.
- The window opens after start-up, so long-lived connections taken earlier, the event bus's
  `LISTEN` above all, are not counted. A test that adds a listener must open it before the
  window.
- Workers are off and the placement cache is warm (B's setup calls run before the window), so
  nothing else uses `s0` during the window. Mallory is a member of A, so her sweep is not
  probed.
- The catalog has its own pool and is not counted; it holds no tenant content.
- When a shard gains a pool (a lock pool, a replica), the stack must count it too
  (`ShardPools::pools`).

A failure reads `tenant B admin: the sweep acquired N connection(s) from shard s0's pools`.
Find the route by bisecting the sweep (each `Attacker` method is one group of operations),
then look for code that reaches a shard without `TenantRouter::services` or `route`, or that
uses a shard-wide service in a request path.

### Proving the tests can fail

`sharded::a_misrouted_route_fails_the_sweep_and_the_probe` builds the same stack with one route,
`/v1/admin/keys`, served by a router that sends every tenant to `s0`, as a route that skipped
the router would. Both checks must catch it: the sweep, because B's admin can no longer read its
own key status, and the probe, because B's calls acquired connections from `s0`. With the gate in
place the misrouted request is refused by `s0` instead, which the sweep reports the same way.
`probe::the_probe_counts_every_acquisition_inside_its_window` checks the instrument itself: it
counts reused and newly opened connections and not the `LISTEN` connection taken before the
window.
