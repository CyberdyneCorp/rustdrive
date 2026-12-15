# Storage usage

Every member can see how much the organization stores and how much of it they stored, and a
tenant admin manages the per-user caps, the plan sync and the usage history. What counts,
whose usage a version counts against, the limits and the refusal rules are in
[storage quotas](../quotas.md). The code is in `crates/application/src/usecases/usage/` and
`crates/interfaces/http/src/routes/usage.rs`; the spec is `quotas`. The Rust client
(`crates/client`) wraps every route.

| Request | Who | Use |
| --- | --- | --- |
| `GET /v1/usage` | `rustdrive:read` | The organization's figures and the caller's own |
| `GET /v1/admin/usage` | `rustdrive:admin`, `drive.admin.quotas` | The same, with the plan's state, the override and the last reconcile |
| `GET /v1/admin/usage/users` | `rustdrive:admin`, `drive.admin.quotas` | Every user with stored bytes or a cap, in pages (`sort`, `pageSize`, `pageToken`) |
| `PUT /v1/admin/usage/users/{subject}/cap` | `rustdrive:admin` and `rustdrive:write`, `drive.admin.quotas` | Set a user's cap: **200** with the user's figures |
| `DELETE /v1/admin/usage/users/{subject}/cap` | `rustdrive:admin` and `rustdrive:write`, `drive.admin.quotas` | Remove a user's cap: **204** |
| `POST /v1/admin/usage/refresh-plan` | `rustdrive:admin`, `drive.admin.quotas` | Sync the plan from Pyloros now: **202** |
| `GET /v1/admin/usage/snapshots` | `rustdrive:admin`, `drive.admin.quotas` | Daily snapshots (`from`, `to`) |

`drive.admin.quotas` is held by the admin role. Without it an admin route answers **403**
`forbidden` and writes an audited `authz.denied` event; a token without the scope answers
**403** `insufficient_scope`.

## The caller's view

```json
GET /v1/usage
{
  "tenant": {"usedBytes": 812345678, "pendingBytes": 0, "limitBytes": 1000000000, "level": 80, "plan": "pro"},
  "caller": {"usedBytes": 12345678, "pendingBytes": 0, "capBytes": null, "level": 0},
  "enforced": true
}
```

- `usedBytes` is the logical size of every stored version (trash included), `pendingBytes`
  the declared lengths of unfinished resumable uploads. Both count toward the limit.
- `limitBytes` (the organization's) and `capBytes` (the caller's) are `null` when there is
  none. `plan` is `null` before the first plan sync or when the installation configures no
  plans.
- `level` is `0`, a warning level (`80`, `95` by default) or `100`.
- `enforced` says whether writes past a limit are refused now: a limit or cap is set and the
  organization's counters have been reconciled once.

Every member and guest may read it, so a refusal can be explained. It names no other user and
no physical (deduplicated) size.

## The admin's view

`GET /v1/admin/usage` adds `planStatus` (`entitled`, `operator`, `fallback`, `unknown_plan`,
`unauthorized`), `entitlementExpiresAt`, `syncedAt` and `syncError` (the last plan sync),
`overrideBytes` and `overrideReason` (the operator's override, which replaces the plan's limit;
only operators set it) and `reconciledAt` (`null` until the counters were first recomputed:
nothing is refused before).

`POST /v1/admin/usage/refresh-plan` queues the organization's plan sync
(`quotas.plan_sync_tenant`) instead of waiting for `quotas.sync_interval_seconds`, for example
right after a plan purchase. Requests within a minute of the last one are accepted and queue
nothing.

## Caps

A cap limits one user inside the organization's limit. It may be set below the user's current
usage: their next upload is refused, nothing they stored is removed.

```json
PUT /v1/admin/usage/users/user-123/cap
{"capBytes": 5000000000}

200 {"subject": "user-123", "usedBytes": 6100000000, "pendingBytes": 0, "capBytes": 5000000000, "level": 100}
```

- `subject` must be a user of the organization (someone who has used Rustdrive in it);
  anyone else is **422** `invalid_subject` and nothing is stored.
- Each change writes the audited `quota.cap_set` event (`subject`, `capBytes`,
  `previousCapBytes`; never in the change feed) and recomputes the user's level, which may
  write `quota.exceeded` or `quota.cleared` for that user.

`GET /v1/admin/usage/users?sort=used` (default) lists users by used bytes, largest first;
`sort=cap` lists capped users first, largest cap first. A page token is bound to its sort.

## Snapshots

The reconcile singleton records each organization's figures once per UTC day.
`GET /v1/admin/usage/snapshots?from=2026-11-01&to=2026-11-30` answers them oldest first:
`day`, `usedBytes` (at the end of the day), `peakBytes` (the day's highest), `pendingBytes`,
`versions`, `plan`, `limitBytes` and `takenAt` (late when no worker ran right after
midnight). Without `to` the range ends yesterday; without `from` it covers 30 days. A range of
more than 400 days, `from` after `to`, or a day not written `YYYY-MM-DD` is **400**
`invalid_request`. Physical bytes are in the operator's snapshots only
([operator API](../ops/operator-api.md)).

## Refusals

A write that would take the organization past its limit, or the caller past their cap, is
**507** `quota_exceeded` with the figures of the scope that refused:

```json
{
  "type": "about:blank", "title": "Insufficient Storage", "status": 507, "code": "quota_exceeded",
  "detail": "your storage cap is reached: 12 of 100 bytes free, 64 needed",
  "scope": "user", "limitBytes": 100, "usedBytes": 88, "requiredBytes": 64
}
```

`usedBytes` includes pending bytes. The public file-request upload answers **507** without
`scope` or any figure. [Files](files.md#storage-quotas) lists the operations it applies to.

## Events

`quota.warning`, `quota.exceeded` and `quota.cleared` are in the [change feed](changes.md),
the live stream and [webhooks](webhooks.md) for holders of `drive.admin.quotas`, and, for a
user's cap, for that user.
