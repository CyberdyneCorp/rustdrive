# Tenant sharding

Phase 8 spreads tenants over several PostgreSQL clusters, called shards. Each tenant (one
organization) lives entirely on one shard, so every transaction stays on one database and the
features that rely on a single database (advisory-lock singletons, `LISTEN/NOTIFY`,
`SKIP LOCKED` job claims, the event watermark, the audit triggers) keep working per shard.
Design and decisions: [phase-8 design](../../../openspec/changes/phase-8-tenant-sharding/design.md)
and [streams](../../../openspec/changes/phase-8-tenant-sharding/streams.md) (T1–T26).

The other guides of this directory, each written by the stream that builds what it describes:
`routing.md` (routing keys, the gate and the isolation tests), `runtime.md` (per-shard workers,
pool sizing, events and readiness), `moves.md` (moving a tenant) and `backups.md` (per-shard
backups and catalog rebuild).

## Topology

```text
            ┌──────────── api / s3 / dav / mcp / sites / worker nodes ────────────┐
            │  TenantRouter: tenant → shard (catalog placement, cached 30 s)       │
            └──────┬──────────────────────┬──────────────────────┬────────────────┘
                   │                      │                      │
           ┌───────▼───────┐      ┌───────▼───────┐      ┌───────▼───────┐
           │ catalog       │      │ shard s0      │      │ shard s1      │
           │ placements,   │      │ tenants A, C… │      │ tenants B, D… │
           │ routing keys, │      │ + replica     │      │ + replica     │
           │ shards, moves │      │  (optional)   │      │  (optional)   │
           └───────────────┘      └───────────────┘      └───────────────┘
                     RustFS, Pyloros, IPFS, Arweave and the KMS are shared
```

- **Catalog**: a small PostgreSQL database, schema `rustdrive_catalog` with its own migrations
  (`migrations-catalog/`). It maps each tenant to its shard and placement epoch, maps the
  tenant-less keys (share-link and file-request token hashes, access key IDs, site slugs) to
  their tenant, registers the shards, and records tenant moves. It holds no tenant content and
  no key material. In a single-database installation it lives in shard `s0`'s database.
- **Shards**: each a full Rustdrive schema (`migrations/`) holding its tenants' rows, with an
  optional streaming replica. A tenant's blobs stay under `t/{short_id}/` in the shared bucket;
  `short_id` is unique across shards because the catalog issues it.
- **Limit**: a tenant is the unit of placement. One tenant larger than a cluster is out of
  scope.

## Configuration

Two forms, never both (startup names one setting of each when both are set):

```toml
# Single database: shard s0, catalog inside it. Every phase-1 to phase-7 install.
[database]
url_file = "/run/secrets/database-url"
```

```toml
# Shards, each with its own connections and pools.
[database.catalog]
url_file = "/run/secrets/catalog-url"   # optional: without it the catalog lives in s0

[database.shards.s0]
url_file = "/run/secrets/s0-url"
audit_url_file = "/run/secrets/s0-audit-url"
replica_url_file = "/run/secrets/s0-replica-url"   # optional
max_connections = 24
lock_connections = 32

[database.shards.s1]
url_file = "/run/secrets/s1-url"
audit_url_file = "/run/secrets/s1-audit-url"
```

Shard IDs are 1 to 16 characters of `a-z` and `0-9`, starting with a letter, so
`RUSTDRIVE_DATABASE__SHARDS__S1__URL_FILE` names shard `s1`. Connection strings are secrets:
from the environment or a `*_file` setting only, refused in the config file, never logged or
printed. The keys, defaults and bounds are in [operations.md](../../operations.md#settings):
`database.catalog.*`, `database.shards.<id>.*`, `worker.shards`, `tenancy.placement` and
`move.*`.

Until the per-shard runtimes land (W2-RUNTIME), a node connects to and serves one shard: `s0`
in the single-database form, else the first configured shard by ID, with that shard's own
`max_connections`, `lock_connections`, `replica_url` and `replica_max_wait_ms`. Every tenant is
routed to it. A node configured with more shards logs a warning at startup naming the shards it
does not serve.

## What each shard enforces

Every shard records the tenants it holds in `tenant_residency` (migration 1105): `importing`
(a move is copying it in), `active`, `fenced` (moving away: reads only) or `departed` (moved
away: rows inert until purged). The table is back-filled `active` for every existing tenant, and
a tenant created on the shard becomes `active` there.

The shard provides the gate as SQL functions (1106). Once the unit of work calls it
(W2-GATE), every tenant-bound transaction enters the tenant first
(`rustdrive_enter_tenant`); in this build no transaction calls it yet, so residency is
recorded but not enforced:

| Residency | Outcome |
| --- | --- |
| `active` at the caller's placement epoch or a later one | The transaction runs; `rustdrive.tenant` is set for it |
| `fenced` | Reads run; the first write fails, and the client gets 503 `tenant_moving` |
| `importing`, `departed`, no row, or an earlier epoch | Refused (`tenant_not_here`); a client sees 503 `shard_unavailable`. With W2-GATE the router re-reads the placement and retries once on the right shard first |

The check takes the tenant's gate lock in shared mode (advisory namespace `0x52440005`), so a
tenant's transactions never wait on each other; a move's fence takes it exclusively for the
instant it flips the residency row.

Background work that reads or writes across tenants sees only the tenants the shard holds:

| Work | Tenants it acts on |
| --- | --- |
| Job claims (and dead-lettering of expired leases), every singleton: trash purge, upload and multipart expiry, quarantine sweep, DAV lock sweep, event purge, webhook and hook-run retention, confirmation purge, outbox prune, ReBAC backfill, IPFS orphan sweep, Arweave reconcile, IPNS republish, anchor scan, audit verification, blob GC and reconciliation | `active` |
| The drain tasks: audit writer (chaining and checkpoints), webhook dispatcher, outbox relay | `active` and `fenced`, so a fenced tenant's pending work is finished before its move copies it |

Each such query filters on `tenant_residency`, and every write passes
`rustdrive_gate_tenant(tenant, allow_fenced)` in the transaction that writes, so a fence waits
for it and a row picked just before the fence is left alone: a query that picks and writes in
one statement gates the rows it picked, and a singleton that lists in one transaction and
writes each item in another (trash purge, quarantine sweep, upload and multipart expiry, the
multipart orphan sweep, IPFS orphan sweep, Arweave reconcile, anchor scan, ReBAC backfill,
audit verification) calls `Tx::gate_tenant` first in each write transaction and skips the
item when it is refused. The audit writer's role may read the residency for that (migration
1108). The IPNS republish writes no rows: it lists only `active` tenants' sites.

Objects in RustFS are deleted only under the tenant gate of the shard where their tenant is
`active`: blob GC takes it with its object-key lock, upload expiry and the multipart orphan
sweep delete staging objects in a transaction that passed it, and multipart expiry (like an
S3 abort) deletes a part's staging object only after a gated transaction deleted the part's
rows and recorded it as an orphan. A job claimed while its tenant was `active` still runs to
the end after a fence (the move's drain step waits for it); apart from the drain tasks, no
job or singleton write starts on a tenant that is not `active`.

The change readers every API process runs (the decision-cache invalidator and the revocation
follower) are not shard-bound writers: they read the event log with no residency filter and
no gate, so a revocation written just before a tenant moved still evicts its cache entries,
and they never queue behind a fence. The webhook dispatcher reads the same listing and gates
each tenant it dispatches for.

`postgres/tests/residency_sweep.rs` proves it: a tenant with every kind of row is set
`importing`, `departed` and `fenced`, every registered singleton ticks and every job kind is
claimed, and none of its rows, objects or IPNS records change, except what the drain tasks
finish under `fenced`; back to `active`, every task succeeds, every kind is claimed and each
singleton's own effect shows. A second test fences the tenant between each list-then-write
singleton's listing and its write, and a third checks that the change readers see a departed
tenant and do not wait for a pending fence. `residency_sweep.txt` lists the singletons and
kinds; the binary's tests build the worker's registry for every combination of the settings
that add a singleton or kind (a `ReBAC` graph, Arweave) and fail when their union differs from
the list, so a new singleton cannot skip the sweep.

Each shard database also carries its identity in `schema_meta` (`shard_id`,
`installation_id`, written once by `rustdrive admin shard add` or `catalog init` through
`rustdrive_claim_shard_identity`, migration 1107). With the per-shard runtimes (W2-RUNTIME) a
node compares it with its configuration at connect and never routes to a database that is
another shard; this build does not check it yet.

## Errors clients see

| Code | When |
| --- | --- |
| 503 `tenant_moving`, `Retry-After: 5` | A write while the tenant's move is fenced; reads keep working |
| 503 `shard_unavailable`, `Retry-After: 5` | The tenant's shard is down, not ready, or not served by the node |

Neither names a shard or another tenant ([API conventions](../../api/conventions.md#retryable-503s)).

## Operator commands

`rustdrive admin shard list|add|set|drain`, `rustdrive admin tenant list|show|place|move|move-status|move-abort`,
`rustdrive admin catalog init|rebuild|reconcile` and `rustdrive admin report usage|jobs|audit`.
Their command lines are fixed; they answer "not implemented in this build" until the phase-8
streams that implement them land (W2-OPS, W2-MOVE-CORE).
