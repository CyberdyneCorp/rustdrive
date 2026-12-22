# Storage quotas and usage

Rustdrive meters every tenant's stored bytes and, when plans are configured, refuses writes
that would take a tenant past its plan's limit or a user past the cap a tenant admin set. This
page describes what counts, who it counts against, how a write is refused and what keeps
working at the limit. The settings are in [operations](operations.md#configuration)
(`quotas.*`, `usage.*`); the permission is `drive.admin.quotas` ([authorization](authz.md)).

## What counts

A tenant's **usage** is the logical size of every version it stores: every version of every
file, live or in the trash, until it is deleted for good. Logical means the plaintext size as
uploaded, never reduced by deduplication or by blobs shared between versions: two uploads of
the same 1 GB file count 2 GB, though they share one blob. The operator API keeps showing the
physical figures beside it, so the saving stays visible.

A tenant's **pending** bytes are the declared lengths of its unfinished resumable uploads
(reservations, below). The limit applies to usage plus pending bytes.

Not counted: metadata documents, labels, annotations, comments, hook outputs, IPFS pins,
Arweave archives (charged to tenant credits), published sites (they serve stored versions),
events and audit rows, S3 multipart parts until the upload completes, and
[thumbnails](thumbnails.md#encryption-and-lifetime): nobody uploaded them, and a view must not
use up the viewer's quota, so making one changes no usage, also at the limit. The same holds for
[AI insights](ai.md#limits), which have a limit of their own, files per organization and day. Both
are stored blobs, so the physical figures include them. A crypto-shredded version keeps counting until it
is deleted.

## Who it counts against: the uploader

A user's usage is the same sum over the versions they created (`created_by`) and the sessions
they opened. The version's creator is:

| Operation | Counts against |
| --- | --- |
| Upload (simple, resumable, WebDAV `PUT`, S3 `PutObject` and multipart completion, MCP) | the uploader |
| Copy | the caller who copies |
| Version restore | the caller who restores (the restore adds a version of the restored size) |
| File-request upload, signed in or anonymous | the request's creator |
| Safe-save merge (WebDAV) | the caller who saved |

Attribution never changes afterwards: moving (also across drives), renaming, sharing,
transferring ownership, trashing and restoring from the trash touch no counter. So a user's
file in someone else's drive counts against the user who uploaded it, and deleting it, by
whoever may, frees that user's usage. A departed user's versions stay attributed to them until
deleted.

## Limits

- **The tenant's limit** is its plan's `quotas.plans.<plan>.storage_bytes`, or the operator
  override when one is set (it may be lower or higher). Without any configured plan nothing is
  limited and usage is still metered. A new tenant starts on `quotas.fallback_plan` until its
  first plan sync, which is queued in its creation transaction (`quotas.plan_sync_tenant`).
- **A user's cap**, set by a tenant admin, limits that user alone, inside the tenant's limit.

A tenant migrated from an earlier release starts with counters that were never reconciled: no
write is refused for it, and no level event is written, until the `usage.reconcile` singleton
has recomputed its counters once. Its earlier `tenants.quota_bytes` became its operator
override ([upgrades](ops/upgrades.md)).

## How writes are refused

Every operation that inserts a version changes the counters in the same transaction as the
version row and its blob reference (`content::reference_version`); every operation that
deletes versions releases them the same way (`content::release_versions`).
`scripts/check_version_accounting.py` fails CI on a blob reference change outside those two.

- **The charge is one conditional update** of the tenant's counter row: it applies only if
  usage plus pending bytes plus the new bytes stay within the limit, then the same on the
  user's row against the cap. When either refuses, the operation fails with
  `quota_exceeded` and its transaction rolls back: no node, version, event or blob reference
  is left. Two writes racing for the last free bytes serialize on the tenant row, and the
  second sees the first one's bytes, so a race never takes usage past the limit.
- **Resumable uploads reserve** their declared length when the session is created (refused
  with `quota_exceeded`, and no session is created, when it does not fit). The commit stores
  the bytes and ends the reservation in one step and is never refused, even if the limit was
  lowered meanwhile: what was reserved may be stored. Terminating the session or its expiry
  frees the reservation. The internal sessions of large S3 and WebDAV bodies reserve the same
  way.
- **Fast checks** refuse a write whose size is known before any byte of the body is read: a
  simple upload with a `Content-Length`, a protocol body of known length, and a copy, checked
  against the total of the copied files. They are advisory; the commit checks again.

The refusal names the scope (`tenant` or `user`), the limit, the used bytes and the bytes
required. An anonymous file-request uploader gets the refusal without any figure.

| Interface | Refusal |
| --- | --- |
| REST, tus creation | 507 Insufficient Storage, `quota_exceeded` |
| WebDAV | 507 Insufficient Storage |
| S3 | 403 `QuotaExceeded` (S3 clients retry 5xx; Ceph RGW answers the same) |
| MCP | tool error naming the scope and the free bytes |
| CLI | exit 7, naming the scope and the free space |
| Web app, TUI | the upload fails with the scope and the free space, and is not retried |
| Public file-request upload | 507 without figures |

Each refusal counts once in `rustdrive_quota_refusals_total{interface,scope}` (`api`, `s3`,
`dav`, `mcp`, and `share` for a file-request upload) on the node that answered it.

## What keeps working at the limit

Only operations that add bytes are refused: uploads, copies, version restores and
file-request uploads. At 100 % (or above it, after a downgrade or a lowered override) a tenant
can still read and download, list, move, rename, share, create links, trash and restore from
the trash, write metadata, delete files and versions, empty the trash, and finish resumable
uploads it had already reserved. The WebDAV safe-save merge is never refused: it removes the
saved file's versions, which include the content it adds. Deleting always frees space, and
writes resume once usage is back under the limit.

## Levels and events

Each scope has a level: `0` (below the first warning), each of `quotas.warning_levels` (`80`
and `95` by default), and `100` (at or past the limit), computed from stored bytes (not
reservations) against the limit or cap. A level rises as soon as a threshold is crossed and
falls only once usage is `quotas.hysteresis_percent` points (2 by default) below it, so usage
hovering at a threshold writes one event.

| Event | When |
| --- | --- |
| `quota.warning` | the level rises to a warning level |
| `quota.exceeded` | the level rises to 100 |
| `quota.cleared` | the level falls back to 0 |

A fall between two warning levels changes the stored level without an event. Each event
carries `scope`, `level`, `previousLevel`, `usedBytes`, `limitBytes`, and `plan` (tenant scope)
or `subject` (user scope). They are written in the transaction of whatever moved the level:
an upload, a delete, a plan change, an override or a cap. A compensation that undoes an
operation which could not complete only adjusts the counters; the next change of the tenant
moves its level.

## Where plans come from

`quotas.plan_source` picks the source of each tenant's plan:

- `operator` (the default): an operator records the plan the organization bought with
  `rustdrive admin quota plan --tenant <org> --plan <name> [--expires <RFC 3339 time>]`. The
  recorded plan applies at once and is audited (`quota.plan_changed`, actor `operator:cli`).
  Rustdrive never calls Pyloros for plans in this mode.
- `pyloros`: the plan sync reads the organization's `rustdrive` entitlements from Pyloros'
  entitlement listing with the `authz.pyloros` service client. Pyloros v0.1.0 refuses a service
  client there, so in this mode every sync fails with `unauthorized` and keeps the cached plan
  until Pyloros allows it ([pyloros](pyloros.md#the-entitlement-directory)).

Either way a tenant's plan resolves the same way. Only grants of the tenant's organization
count; a user's personal grant never does. A grant is current while it is `active`, not
revoked and not expired. Among current grants the plan with the largest configured limit wins
(ties go to the smaller name). A tenant without a current grant gets `quotas.fallback_plan`
(`plan_status` `fallback`). A tenant whose grants name only plans missing from `quotas.plans`
also gets the fallback plan, with `plan_status` `unknown_plan` and the
`RustdriveQuotaUnknownPlan` alert; add the plan to the table or set an override.

## The plan sync

The `quotas.plan_sync` singleton (one per shard) syncs every tenant the shard holds `active`
once per `quotas.sync_interval_seconds` (900 by default). It ticks every minute and takes each
tick's share of the tenants, at most `quotas.sync_concurrency` lookups at a time, each bounded
by `quotas.sync_timeout_ms`. A tenant that is fenced, importing or gone is skipped. Each tenant
is written in its own transaction: the plan, its status, the entitlement and its expiry, and
the limit. When the plan or the limit moved it also writes `quota.plan_changed` (hidden,
audited) and recomputes the tenant's level, which may write `quota.exceeded` when a plan
shrinks below what is stored. The sync also applies a change of a plan's size in
`quotas.plans` at the next pass, even while Pyloros is unreachable.

`rustdrive admin quota sync --tenant <org>` queues the tenant's sync job
(`quotas.plan_sync_tenant`), which a worker runs within seconds. New tenants get one at
creation.

### Failing open

A lookup that fails (timeout, connection error, 401 or 403, 429, 5xx, an unreadable answer)
never shrinks a limit: the plan, its limit and the entitlement stay as they were. The sync
records the error and the count of failures in a row (`sync_error`, `sync_failures`, shown by
`quota status`). It counts the failure in `rustdrive_quota_plan_sync_failures_total{reason}`.
A 401 or 403 sets `plan_status` to `unauthorized`. A tenant never synced gets the fallback
plan. `rustdrive_quota_plan_sync_age_seconds` is the age of the oldest successful sync, and
`RustdriveQuotaPlanSyncStale` fires past an hour. Enforcement reads only the shard, so uploads
within the cached limit go on through any Pyloros outage.

## Overrides

`rustdrive admin quota override --tenant <org> (--bytes <n> | --clear) --reason <text>` sets or
clears a limit that replaces the plan's (lower or higher). Both are audited as
`quota.override_set` with the reason and actor `operator:cli`, and recompute the level. No
REST endpoint changes an override.

## The reconcile

The `usage.reconcile` singleton (one per shard) recomputes each `active` tenant's counters
once per `usage.reconcile_interval_seconds` (6 hours by default). Tenants never reconciled go
first. For each tenant it reads the counters and the sums of the versions and open upload
sessions in one read-only `REPEATABLE READ` snapshot, which locks nothing, so uploads never
wait for it. Its statements are bounded by `usage.reconcile_timeout_seconds`. A second, short
transaction then adds the difference to the counters, so changes committed after the snapshot
are kept. A non-zero drift writes `usage.corrected` (hidden) with the old and new figures per
scope, recomputes the levels and counts in `rustdrive_usage_corrections_total{scope}` and
`rustdrive_usage_drift_bytes{scope}`. `RustdriveUsageDriftRecurring` fires when one scope is
corrected three times in a day: some write path is not counting. User rows with nothing stored
or pending and no cap are deleted. The first reconcile of a migrated tenant also makes it
enforced.

`rustdrive admin usage reconcile --tenant <org> [--dry-run]` reconciles one tenant now and
prints the drift per scope (with `--dry-run`, only prints it).

A tenant's counters, plan, caps and snapshots live on its shard and move with it
([tenant moves](ops/sharding/moves.md)): the destination enforces the same limits from the same
figures after the cut-over. The plan sync and the reconcile leave a tenant alone on a shard that
is importing it, has fenced it or no longer holds it.

## Daily snapshots

On its first visit of a tenant after 00:00 UTC, the reconcile writes the day that ended: the
closing stored bytes, the day's peak, pending bytes, physical bytes (the active blobs after
deduplication), the version count, the plan and the effective limit. It then starts the new
day's peak. A day missed because no worker ran over midnight is written at the next visit,
with `taken_at` showing when; days missed entirely are not filled in. Snapshots older than
`usage.snapshot_retention_days` (400) are pruned. Nothing is sent to Pyloros. Tenant admins
read their tenant's days at `GET /v1/admin/usage/snapshots` ([usage API](api/usage.md)),
operators every tenant's, with physical bytes, at `/v1/operator/usage/snapshots`
([operator API](ops/operator-api.md)) or with `rustdrive admin usage snapshots (--tenant <org> |
--all) --from <day> --to <day> [--csv]`. The CSV columns are `organization, day, logical_bytes, peak_bytes, reserved_bytes,
physical_bytes, versions, plan, limit_bytes, taken_at`.

## In the web app

- **Usage bar.** The sidebar shows your used storage against your cap, when you have one, and
  the organization's against its limit. The bars change color at 80 %, 95 % and 100 %. Without a
  limit only the used size is shown.
- **Warning banner.** From 80 % of either limit a banner names the limit and the free space.
  Dismissing it hides it until you sign in again (a page reload counts) or the level rises. At
  100 % it stays: new uploads are refused, and deleting files still works.
- **Refused uploads.** The upload queue marks the file "Failed: storage quota exceeded" and says
  whether the organization's storage is full or your cap is reached, with the free space. It is
  not retried automatically; free some space, then press **Resume**.
- **Admin → Usage** (needs `drive.admin.quotas`). Shows the plan, its status and last sync, the
  limit, the operator's override (read-only) and the last 30 days, and lists users with their
  used and pending bytes. **Set cap**, **Change cap** and **Clear** manage a user's cap, in GB of
  1024³ bytes. **Refresh plan** queues a plan sync, which the worker runs.

Trashed files and old versions count. To free space, empty the trash or delete versions.

## In the terminal

- `rustdrive usage [--json]` prints your figures and the organization's; a refused write exits 7
  ([CLI](cli.md#storage-usage)).
- `rustdrive tui` shows them under the Files panes and in a Home tile, and has Admin → Usage for
  caps and plan refreshes. Its cap field takes a unit: `20 GB` is 20 × 10^9 bytes and `20 GiB`
  20 × 2^30 ([TUI](tui.md#admin-4)).

## Operator commands

The commands need no running server. `usage snapshots` reads every configured shard, like
`admin report`, and fails rather than export a partial range when one does not answer. The
others act on the shard that holds the tenant (with several shards, where the catalog places
it). While a move fences the tenant, `plan`, `override`, `sync` and `reconcile` change nothing
and exit non-zero: run them again once the move ended. An unknown organization exits non-zero.

| Command | Does |
| --- | --- |
| `rustdrive admin quota plan --tenant <org> --plan <name> [--expires <time>]` | records and applies the plan (`operator` plan source only) |
| `rustdrive admin quota override --tenant <org> (--bytes <n> \| --clear) --reason <text>` | sets or clears the override |
| `rustdrive admin quota status --tenant <org>` | prints the plan, its status, limits, override, entitlement, sync state and usage |
| `rustdrive admin quota sync --tenant <org>` | queues a plan sync of the tenant |
| `rustdrive admin usage reconcile --tenant <org> [--dry-run]` | reconciles the tenant now and prints the drift |
| `rustdrive admin usage snapshots (--tenant <org> \| --all) --from <day> --to <day> [--csv]` | lists daily snapshots |
