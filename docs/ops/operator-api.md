# The operator API

`/v1/operator/*` is the read-only view of a whole installation: shards, tenant placements,
moves, usage and job backlogs. The console TUI reads it, and `rustdrive admin shard list` and
`tenant list|show` use the same application use cases on the command line
(`crates/application/src/operator/`). It never writes, and it never returns tenant content.

It is off by default. Enable it on the api role:

```toml
[operator]
enabled = true
org_id = "ops"          # the operator organization; required when enabled
cache_seconds = 5       # 0 turns the answer cache off; at most 60
rate_per_minute = 120   # per subject, from 1 to 10000
```

When `operator.enabled` is false the routes are not mounted and answer **404**. The OpenAPI
document lists them either way. When it is true, an anonymous caller gets 401 and a tenant user
gets 403, so any caller can tell whether the operator API is on. That is all it learns: no
counts, no tenant existence, no data. The 403 keeps the `insufficient_scope` diagnostic. The keys are described in [operations.md](../operations.md#settings).

## Endpoints

Every endpoint is a `GET`. Every answer carries `generatedAt`. An answer that asks each shard
(overview, tenants, tenant, usage, usage snapshots, jobs) also carries `shardsFailed: [{shard, reason}]`. A shard
that does not answer within 5 s, that fails, or that this node does not serve ("not served by the
answering node") is listed there, and its figures are left out of the answer. The other shards
still answer. A `reason` holds at most 300 characters.

| Path | Answer |
| --- | --- |
| `/v1/operator/overview` | Shard states and readiness, tenants by placement state, unfinished moves by step, job totals, audit totals, usage totals, and this node's version, roles, start time and transfer totals |
| `/v1/operator/shards` | Per shard: state, `acceptsTenants`, weight, tenant count, `ready` (`null` when this node does not probe it) and the probe's error code |
| `/v1/operator/tenants?shard&state&pageSize&pageToken` | Placements in order of organization ID, with usage (`null` when the shard failed) and counts of each routing-key kind |
| `/v1/operator/tenants/{orgId}` | One placement plus its short ID, usage, audit state and at most 20 moves, newest first |
| `/v1/operator/moves?state=unfinished\|finished\|all&pageSize&pageToken` | Moves, newest first, with the mode's step sequence (`steps`) and the current `stepIndex` |
| `/v1/operator/moves/{moveId}` | One move plus `fencedAt`, `force`, `leaseHeld`, `startedBy`, a verification summary and, for online moves, `syncRestarts` and `pass1Chunks` |
| `/v1/operator/usage?top` | Per shard: bytes, blobs and tenants; the `top` tenants by bytes (1 to 100, default 20) |
| `/v1/operator/usage/snapshots?org&from&to&pageSize&pageToken` | Daily usage snapshots, by organization then day: `usedBytes`, `peakBytes`, `pendingBytes`, `physicalBytes`, `versions`, `plan`, `limitBytes`, `takenAt`, and the answering `shard` |
| `/v1/operator/jobs` | Per shard and job kind: queued, running, dead and the oldest due age |

### Storage figures

A tenant's `bytes` and `blobs` (tenants, tenant, usage `top`) are physical: its live blobs after
deduplication, what the installation pays for. Next to them, from the tenant's quota rows on
its shard ([quotas.md](../quotas.md)):

| Field | Meaning |
| --- | --- |
| `logicalBytes` | Every stored version at its uploaded size, trash included: the figure the quota counts. `0` when the tenant has no usage row yet |
| `limitBytes`, `quotaBytes` | The effective limit: the operator override, else the plan's limit. `null`: unlimited, or no quota row |
| `plan` | The cached plan name, `null` when none was resolved |
| `planStatus` | How the plan was resolved: `entitled`, `operator`, `fallback`, `unknown_plan` or `unauthorized` |
| `level` | `0`, the warning level reached, or `100` |

On tenants and tenant, every one of these is `null` when the tenant's shard did not answer.

### Usage snapshots

`/v1/operator/usage/snapshots` reads the `usage_snapshots` rows the daily snapshot job writes,
with the physical bytes the tenant-facing history leaves out. `from` and `to` are UTC days
(`YYYY-MM-DD`); `to` defaults to yesterday and `from` to 30 days before `to`. A range where
`from` is after `to`, or longer than 400 days, answers 400 `invalid_request`.

- With `org`, only that tenant's shard is asked; an unknown `org` answers 404.
- Without it, the answer pages over placements in organization order: `pageSize` counts
  tenants (1 to 100, default 20) and a page holds every day of the range for each of them, so
  one tenant's days never straddle two pages. Each shard is asked once per page, and a shard
  that does not answer is named in `shardsFailed`.

A stored plan that is not a valid plan name reads as `null`, so the column never carries free
text into the answer.

`pageSize` is 1 to 500 (default 100) on the other lists. Page tokens are signed and bound to the query: a token from
`?state=active` is refused (400) on `?state=moving`. An unknown `orgId` or `moveId` answers 404,
and a malformed parameter answers 400.

## Who may call it

A caller needs all of the following, checked in this order:

1. A valid access token (otherwise **401**).
2. The `rustdrive:admin` scope (otherwise **403** `insufficient_scope`). `rustdrive login --admin`
   (added by the console TUI change) asks for it.
3. The install permission `drive.operator.read` in the token's `org_permissions` for the operator
   organization, `operator.org_id` (otherwise **403** `forbidden`). The denial is written as an
   `authz.denied` event with `target_kind` `install_permission`.
4. Room in the per-subject rate limit (otherwise **429** with `Retry-After`).

The permission counts only in the operator organization. A tenant admin who grants it to
themselves in their own organization gets 403. No product role implies it: the `admin` role of
[authz.md](../authz.md) does not reach the operator API. When the server cannot tell whether a
caller holds the permission (the token carries no role claims, or the identity provider is
unreachable), authorization is undecided: it answers **503** with `Retry-After` and never allows
or denies. When an authorized caller's answer cannot be computed (the catalog is unreachable),
it also answers **503** with `Retry-After`. So does a request whose rate-limit permit cannot be
taken (the catalog that keeps the count is unreachable) and a denial whose `authz.denied` event
cannot be written: the request is refused, never allowed, and the client may retry. Setting up the permission in
Pyloros is described in [pyloros.md](../pyloros.md#the-operator-permission).

## What is never returned

The answers carry only IDs (tenant UUIDs, organization IDs, shard IDs, move UUIDs), counts,
byte sizes, epochs, states, timestamps, and error codes or reasons that Rustdrive produced. They
never carry:

- file, folder, label, metadata, group, webhook, hook, site or link names;
- routing keys (share-link tokens, file-request tokens, access-key IDs, site slugs), only their
  counts;
- user subjects, apart from a move's `startedBy`, which is the operator who started it;
- URLs, connection strings, or the raw JSON a move records. `verification` is reduced to
  `tablesChecked` and `tablesDiffering`. `replication` and the pass-1 checkpoints, which hold
  key values of tenant rows, are not returned at all.

Two tests guard this. `crates/interfaces/http/tests/operator_schema.rs` walks every schema
reachable from an operator response and fails on a property missing from its allowlist, so a
new field needs a reviewed allowlist change. A marker test seeds tenant data with a marker
string and checks that no operator answer contains it. It runs over the fakes
(`crates/application/src/operator/tests.rs`) and over Postgres with two shards
(`crates/adapters/postgres/tests/operator_reads.rs`).

## Cache and limits

- **Answer cache.** Each node keeps each answer for `operator.cache_seconds` (5 s by default),
  keyed by the endpoint and its query. Concurrent callers of the same key share one computation,
  so ten consoles polling the overview cause one fan-out per period. A failure is not cached.
- **Rate limit.** `operator.rate_per_minute` requests per subject per minute (120 by default),
  counted in the catalog database so that every api node shares the count. The limit is taken
  after authorization, so it does not bound denials: each denied request writes one
  `authz.denied` event in the caller's own tenant, as a denied product permission does. The
  server sets no limit of its own on those: put a per-client limit on `/v1/operator/` at the
  reverse proxy if tenant members could flood their own audit log.
- **Node figures.** The overview's `node` block describes the node that answered. Behind a load
  balancer, two answers can come from different nodes. The node's version and start time tell
  them apart.

## Logs and metrics

Each operator request writes an `info` log line "operator read" with the subject, the route,
the status and the outcome, inside the request's span, which carries the request ID and path. It writes no tenant audit event,
because it reads no tenant's content. The counter
`rustdrive_operator_requests_total{endpoint, outcome}` counts requests. `outcome` is one of
`ok`, `unauthenticated`, `denied`, `rate_limited`, `unavailable` and `error`.
