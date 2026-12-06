# Webhooks

A webhook subscription delivers the change feed's events to an HTTPS receiver as signed POST requests. The code is in `crates/application/src/usecases/webhooks/` and `crates/interfaces/http/src/routes/webhooks.rs`; the spec is `webhooks` (phase 5, decisions C7 to C11 of `openspec/changes/phase-5-events-hooks/`). The Rust client (`crates/client`) wraps every route.

| Request | Who | Use |
| --- | --- | --- |
| `GET /v1/webhooks` | `rustdrive:read` | The caller's subscriptions, newest first, in pages (`pageSize`, `pageToken`); a tenant admin with `rustdrive:admin` lists every subscription of the tenant |
| `POST /v1/webhooks` | `rustdrive:write`, `drive.webhooks.manage` | Subscribe: **201** with the subscription and its signing secret |
| `GET /v1/webhooks/{id}` | `rustdrive:read`, owner | One subscription, without its secret |
| `PATCH /v1/webhooks/{id}` | `rustdrive:write`, `drive.webhooks.manage`, owner | Change `targetUrl` or `filter`, disable (`active: false`) or re-enable (`active: true`): **200** |
| `DELETE /v1/webhooks/{id}` | `rustdrive:write`, `drive.webhooks.manage`, owner | Delete the subscription and its delivery log: **204** |
| `GET /v1/webhooks/{id}/deliveries` | `rustdrive:read`, owner | The delivery log, newest first, in pages |
| `POST /v1/webhooks/{id}/replay?from=<cursor>` | `rustdrive:write`, `drive.webhooks.manage`, owner | Deliver every matching event after a change-feed cursor again: **202** |

## Who may subscribe

`drive.webhooks.manage` is held by the admin role. Members and guests do not hold it unless their organization grants it (`org_permissions`); without it a write answers **403** `forbidden` and writes an audited `authz.denied` event. A subscription belongs to the member who created it: only that owner, or a tenant admin acting with a `rustdrive:admin` token, sees or changes it. Anyone else gets **404** `not_found`, exactly as for an ID that does not exist or belongs to another tenant. A tenant admin may disable, re-enable, delete and replay another member's subscription, but only its owner changes its `targetUrl` or `filter`: an admin's `PATCH` naming either on someone else's subscription is **404** and changes nothing. Deliveries are authorized against the owner, so a retarget would send the owner's events to a receiver the owner never chose.

## Creating a subscription

```json
POST /v1/webhooks
{
  "targetUrl": "https://hooks.example.com/rustdrive",
  "filter": {"folderIds": ["…"], "kinds": ["file.created"], "mimeTypes": ["image/*"]}
}
```

- `targetUrl` is an absolute `https://` URL of at most 2,048 characters, without user information or fragment. Its host is written in ASCII (punycode for internationalized names). A malformed URL is **400** `invalid_request`.
- The egress guard checks the target before anything is stored, and again on every change of `targetUrl`: plain `http`, a host outside the tenant's egress allowlist, a host that resolves to a private, loopback, link-local, unique-local, multicast or cloud metadata address, or one that does not resolve, is **422** `egress_blocked`. The answer names the class of refusal (`scheme`, `not_allowlisted`, `private_address`, `unresolvable`, `url`), never a resolved address. A guard that cannot decide answers **503** `unavailable`; a target is never accepted unchecked.
- `filter` is optional; each of its lists holds at most 50 entries, and an empty or absent list does not restrict. `driveIds` and `folderIds` must name drives and folders the caller can read (**404** otherwise, as for any unreadable node); a folder matches its whole subtree. `kinds` are change-feed kinds that readers see (`file.created`, `file.renamed`, `hook.completed`, …); an unknown kind, an audit-only kind such as `webhook.created`, or an actor-only kind such as `file.starred` is **400**. `mimeTypes` are `type/subtype` or `type/*`, matched ignoring case and parameters.
- A subscription receives only events committed after it was created.

The answer carries the signing secret, `whsec_` followed by the base64 of 32 random bytes (the Standard Webhooks format), with `Cache-Control: no-store`. It is shown this once: the server keeps it sealed under the tenant's key and no later read returns it. Store it in the receiver's configuration; to change it, delete the subscription and create a new one.

## Status, disabling and deleting

A subscription is `active` or `disabled`, with `disabledReason` `owner` (disabled through `PATCH {"active": false}`) or `delivery_failures` (every delivery failed for `webhooks.failure_window_hours`, 24 by default; `failingSince` shows since when). Disabling abandons the deliveries still waiting for an attempt. `PATCH {"active": true}` re-enables a disabled subscription and clears `failingSince`; a patch that changes nothing records nothing. `DELETE` removes the subscription with its delivery log.

## The delivery log

`GET /v1/webhooks/{id}/deliveries` lists the attempts, newest first: the `webhookId` the receiver saw (the same for every attempt and replay of one event), the event `kind` and `fileId`, the `attempt` number, its `status` (`succeeded`, `failed`, `skipped_unauthorized`, `blocked_egress`), the receiver's `responseCode` when it answered, the failure class as `error` (`timeout`, `network`, `too_large`, `http_status`, or a refusal class) and the time. A delivery whose first attempt is still queued has no line yet, so every page holds up to `pageSize` attempts. Deliveries are kept as long as their events (`changes.retention_days`).

## Replay

`POST /v1/webhooks/{id}/replay?from=<cursor>` takes a cursor of the change feed (`GET /v1/changes/start-cursor`, a `nextCursor` of `GET /v1/changes`, or an `id` of the event stream) and queues the delivery of every event after it that the subscription's filter matches, up to the newest event committed at the request; it answers **202** `Accepted`. An expired cursor is **410** `cursor_expired` and a malformed one **400**; nothing is queued then. A disabled subscription is **409** `conflict`: enable it first. So is a subscription whose previous replay is still queued or running: one replay per subscription runs at a time, and the request changes nothing. Events from before the subscription existed, and events already deleted by retention, are not delivered. Each replay is a new generation: the same event can be delivered again by a later replay, with the same `webhook-id`, so receivers that deduplicate on it see a replayed event once.

## Deliveries

Each delivery is an HTTPS POST of `{"type": <kind>, "timestamp": <event time>, "data": <the change-feed entry>}` signed per the [Standard Webhooks](https://www.standardwebhooks.com/) specification: `webhook-id` (`msg_` and the hex SHA-256 of the subscription ID and the event's sequence number), `webhook-timestamp` (the attempt's Unix time) and `webhook-signature` (`v1,` and the base64 HMAC-SHA256, keyed with the secret's bytes after `whsec_`, of `webhook-id.webhook-timestamp.body`). Bodies carry IDs and changed fields, never file content. Before every attempt the server checks that the subscription is active and that its owner still holds `drive.webhooks.manage` and can read the event's file; otherwise nothing is sent and the attempt is logged `skipped_unauthorized`. A 2xx answer succeeds; anything else, including a redirect, which is never followed, is retried after 30 s, 2 min, 10 min, 30 min, 1 h and then hourly, until the failure window disables the subscription. A target the egress guard refuses at delivery time is logged `blocked_egress` and not retried.

## Events

Creating, updating, disabling, deleting and replaying a subscription write the audited `webhook.created`, `webhook.updated` (with `changes`: the changed fields), `webhook.disabled` (with `reason`), `webhook.deleted` and `webhook.replayed` (with `generation`, `from_seq` and `up_to_seq`) events. Each names the actor, the `subscription_id`, the `owner` and the target's host, never its path, its query or the secret. They are audit-only and never in the change feed.
