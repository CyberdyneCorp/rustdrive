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
events and audit rows, and S3 multipart parts until the upload completes. A crypto-shredded
version keeps counting until it is deleted.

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
| Public file-request upload | 507 without figures |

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
