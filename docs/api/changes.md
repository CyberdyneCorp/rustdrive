# Change feed

`GET /v1/changes` tells a client what changed since it last looked, so it can keep a local copy in sync without listing everything again. The code lives in `crates/application/src/usecases/changes/` and `crates/interfaces/http/src/routes/changes.rs` (the live stream in `changes/watch.rs` and `routes/changes_watch.rs`); the specs are `change-feed` and `event-streaming`.

## Endpoints

| Request | Scope | Answer |
|---|---|---|
| `GET /v1/changes/start-cursor` | `rustdrive:read` | `{"cursor": "..."}`: the current end of the feed |
| `GET /v1/changes?cursor=...&driveId=...&pageSize=...` | `rustdrive:read` | `{"changes": [...], "nextCursor": "...", "upToDate": true}` |
| `GET /v1/changes/watch?cursor=...&driveId=...&kinds=...` | `rustdrive:read` | A Server-Sent Events stream of the same changes, pushed as they commit; see [Live stream](#live-stream) |

`cursor` is required. `driveId` limits the answer to one drive; `pageSize` is 1 to 1000 (default 100).

Each change carries IDs and the changed fields, never file content:

```json
{
  "kind": "file.renamed",
  "fileId": "0190a5e0-...",
  "driveId": "0190a5e0-...",
  "actor": "user-123",
  "at": "2026-12-04T12:00:00Z",
  "fields": {"name": {"old": "draft.txt", "new": "final.txt"}}
}
```

Kinds: `file.created`, `file.updated`, `file.moved`, `file.renamed`, `file.trashed`, `file.restored`, `file.deleted`, `file.starred`, `file.unstarred`, `version.created`, `version.updated`, `version.deleted`, `trash.emptied`, `drive.created`, `drive.updated`, `drive.member_added`, `drive.member_removed`, `file_request.created`, `file_request.updated`, `file_request.closed`, `file_request.deleted`, `file_request.upload_received` (see [File requests](file-requests.md)), `metadata.updated` (see [Metadata](metadata.md#events)). A client ignores kinds it does not know. A large permanent delete arrives as several `file.deleted` of the same node, with `partial: true` on all but the last; the node is in the trash, and cannot be restored, from the first.

## Syncing

1. Fetch a start cursor, then take the full listing you want to mirror. Store the cursor.
2. Call `GET /v1/changes?cursor=<stored>` and apply the changes in the order given.
3. Store `nextCursor` (it is always present) and use it for the next call.
4. `upToDate: false` means more changes are waiting: call again at once, even when the page is short or empty (the server reads at most 10,000 changes per call, see below). `upToDate: true` means you are up to date; poll again later. Do not infer either from the page's length.

Repeating a call with the same cursor returns the same changes, so a client that crashes before storing `nextCursor` simply applies them again. Apply changes idempotently (for example, a rename to the name the file already has is a no-op).

### Resume example

Fetch a start cursor, let five changes happen, then list from the cursor. `scripts/smoke/changes.sh` runs exactly this block against a server and checks that it prints the output below, so the example stays correct; the CI `smoke` job runs it on every pull request.

<!-- smoke:resume:begin -->
```bash
API=${RUSTDRIVE_URL:-http://127.0.0.1:8080}
AUTH="Authorization: Bearer $RUSTDRIVE_TOKEN"
JSON="Content-Type: application/json"

# 1. Remember where the feed ends now.
cursor=$(curl -fsS -H "$AUTH" "$API/v1/changes/start-cursor" | jq -r .cursor)

# 2. Five changes happen: a shared drive is created and renamed four times.
drive=$(curl -fsS -H "$AUTH" -H "$JSON" -d '{"name":"Feed demo"}' "$API/v1/drives" | jq -r .id)
for n in 1 2 3 4; do
  curl -fsS -o /dev/null -X PATCH -H "$AUTH" -H "$JSON" \
    -d "{\"name\":\"Feed demo $n\"}" "$API/v1/drives/$drive"
done

# 3. Resume from the cursor, two changes per page, until the feed is up to date.
while :; do
  page=$(curl -fsS -H "$AUTH" "$API/v1/changes?cursor=$cursor&driveId=$drive&pageSize=2")
  echo "$page" | jq -c '.changes[] | {kind, name: (.fields.name | .new? // .)}'
  cursor=$(echo "$page" | jq -r .nextCursor)
  [ "$(echo "$page" | jq .upToDate)" = true ] && break
done
```
<!-- smoke:resume:end -->

It prints the five changes in commit order:

<!-- smoke:resume-output:begin -->
```text
{"kind":"drive.created","name":"Feed demo"}
{"kind":"drive.updated","name":"Feed demo 1"}
{"kind":"drive.updated","name":"Feed demo 2"}
{"kind":"drive.updated","name":"Feed demo 3"}
{"kind":"drive.updated","name":"Feed demo 4"}
```
<!-- smoke:resume-output:end -->

## Ordering

Changes come in commit order: a change is never listed before one that committed earlier and affects the same item. Event numbers are drawn when a change is written, but transactions commit in another order, so the feed only reads up to a *safe watermark*: the highest number below which every writer has committed or rolled back. In PostgreSQL each event writer holds a shared advisory lock from just before it draws its number until it ends; the feed takes the last number drawn and waits for the writers holding the lock at that moment (`migrations/0250_events_feed.sql`). Transactions that write no events never hold the feed back.

That wait is normally a few milliseconds. If a writer stays open for more than 2 seconds, the call answers **503** `unavailable` with `Retry-After: 1`; retry with the same cursor. The wait covers event writers of every tenant, so code that writes events appends them as the last step before commit (`crates/application/src/ports/event_writer.rs`). A wait over 500 ms logs a warning naming the writers' virtual transaction IDs, which `pg_locks` and `pg_stat_activity` map to a session.

## What a caller sees

The feed is authorized when it is read, not when the change was made:

- Only changes the caller can read *now* are returned: those in drives they read, and those of files and folders shared with them (directly, through a group or with the organization), including what is inside a shared folder. A member removed from a shared drive, or a user whose share is revoked, stops seeing those changes, including older ones still ahead of their cursor. The cursor still moves past them.
- Changes of a quarantined file are hidden from everyone, the drive's owner included, until it is released.
- The deletion for good of a file or folder the caller reads only through a share is not in their feed: once it is gone, nothing grants them read on it. A client that mirrors shared items checks them when it resyncs (a deleted item answers 404 and drops out of `GET /v1/shared-with-me`). Members of the drive see the deletion.
- Only the events of drives the caller reads, and of drives holding something shared with them, are read at all. One call reads at most 10,000 of those changes, visible or not, 1,000 at a time. A caller who can see few changes in a busy drive may therefore get a short page, even an empty one, with `upToDate: false`; the next call continues from its cursor.
- `driveId` for a drive the caller cannot read answers **404** `not_found`, like any other endpoint (decision A15), and records an `authz.denied` event.
- Denials, key operations and admin actions never appear (decision A5); they are in the audit log.
- `file.starred` and `file.unstarred` reach only the user who starred.
- The storage level events `quota.warning`, `quota.exceeded` and `quota.cleared` belong to no drive. They reach holders of `drive.admin.quotas`, and an event about one user's cap (`scope: "user"`) also reaches the user it names (`subject`). They are never in a feed narrowed to a `driveId`. Their fields are `scope`, `level`, `previousLevel`, `usedBytes`, `limitBytes`, and `plan` or `subject` ([storage quotas](../quotas.md#levels-and-events)).

## Cursors

A cursor is opaque. The server signs it with `api.signing_key` and binds it to the caller's tenant (not to `driveId`: a client may change its filter between calls). A tampered cursor, or one used in another tenant, answers **400** `invalid_request`.

## Retention

A cursor is valid for `changes.retention_days` (30 by default) after the time of the position it points to, not after it was issued. A page with `upToDate: true` (or a start cursor) points to the end of the feed, so its `nextCursor` is valid for the full window. A page with `upToDate: false` points into a backlog, so its `nextCursor` is only as fresh as the last change the server read for it: a client that falls far behind and pages slowly through old changes can still get a 410. The window in force when the cursor comes back applies, so lowering `changes.retention_days` also expires cursors issued under the longer one. An expired cursor answers **410** `cursor_expired`: the client discards its cursor, fetches a new start cursor and does a full resync.

The `changes.purge` singleton on worker nodes deletes events older than the retention window plus one day (`GRACE`), so a cursor that has not expired never resumes past a deleted event. Events flagged for the audit log stay until the audit writer has chained them.

## Tenant moves

An operator can move an organization to another database shard ([moving a tenant](../ops/sharding/moves.md)). Clients do not need to do anything:

- Cursors, SSE message `id`s and `Last-Event-ID` keep working. Events keep their numbers when they move, and the new shard numbers later events after them. A cursor handed out before the move continues right after its position: every change appears once, in commit order.
- While the move holds the organization's writes (in a fenced move while its data is copied, at most `move.max_fenced_seconds` unless the operator forces a longer move; in an online move only for its final catch-up, a few seconds, or up to about a minute more if the process moving it stops during that window), reads and the change feed keep answering. Writes answer **503** `tenant_moving` with `Retry-After`; retry them after that delay. *(Phase 8, with the request gate; this release refuses them without the `tenant_moving` code.)*
- A live stream is ended when the organization's shard changes. The client reconnects with `Last-Event-ID` as after any other end of the stream. *(Phase 8, with the per-shard runtime.)*
- Each webhook event is delivered once per `webhook-id`. Deliveries made before the move are not sent again, and pending ones carry on from the new shard. *(Phase 8, with the request gate's residency filter on delivery claims.)*

## Live stream

`GET /v1/changes/watch` pushes the feed as [Server-Sent Events](https://html.spec.whatwg.org/multipage/server-sent-events.html) instead of making the client poll. It shows exactly what `GET /v1/changes` would, in the same order, authorized the same way, so a client can switch between the two at any time.

| Parameter | Meaning |
|---|---|
| `Last-Event-ID` header | Resume after this cursor. Wins over `cursor`. |
| `cursor` | Resume after this cursor (a feed cursor or a message `id`). |
| `driveId` | Only changes in this drive. A drive the caller cannot read is **404**. |
| `kinds` | Comma-separated kinds, for example `file.created,file.trashed`. A kind the feed does not have, or one it never shows (such as `authz.denied`), is **400**. |

Without `Last-Event-ID` or `cursor` the stream starts at the current end of the feed. The stream looks like this:

```text
retry: 2000

id: <cursor>
data: {"kind":"file.renamed","fileId":"0190a5e0-...","driveId":"0190a5e0-...","actor":"user-123","at":"2026-12-04T12:00:00Z","fields":{"name":{"old":"draft.txt","new":"final.txt"}}}

:

```

- The first line, `retry: 2000`, asks the client to wait 2 seconds before reconnecting.
- Each message carries one change as `data` (the same JSON as an entry of `changes` in `GET /v1/changes`) and its cursor as `id`. Messages have no `event:` name. The `id` is a feed cursor: `GET /v1/changes?cursor=<id>` continues right after that change, and a feed cursor works as `Last-Event-ID`.
- A message with an `id` and no `data` is a checkpoint: the stream read past changes the caller may not see (other drives, nodes the caller cannot read, kinds outside `kinds`), and resuming from that `id` skips them. `EventSource` records it as `lastEventId` without firing an event. A checkpoint follows each read while the stream catches up over a backlog, and replaces the keep-alive comment otherwise.
- A `:` comment line is sent after `changes.watch_keepalive_seconds` (20 by default) without a message, so proxies and clients can tell an idle stream from a dead one.
- On a server with a read replica, a `: consistency <token>` comment line (`e{epoch}:{lsn}`, opaque to clients) comes before each batch of changes: a [consistency token](conventions.md#consistency-tokens) to send with the requests the changes prompt. `EventSource` ignores it like any comment.
- The server ends a stream after `changes.watch_max_seconds` (900 by default), when the node shuts down (both also while it catches up over a backlog or has changes read but not yet sent), or when a read fails (for example after the caller lost read access to the `driveId` drive). The client reconnects with `Last-Event-ID` set to the last `id` it received, and a fresh access token: the token is only checked when the stream opens.
- Responses carry `Cache-Control: no-store` and `X-Accel-Buffering: no`. Proxies in front of the API must not buffer `text/event-stream` (see [Operating Rustdrive](../operations.md#event-bus)).

**Resume.** Reconnecting with `Last-Event-ID: C` delivers every change after `C` the caller may see, in commit order, before any later change. An expired cursor is **410** `cursor_expired`, answered before the stream opens: discard it, fetch a start cursor and resync, as for `GET /v1/changes` (see [Retention](#retention)). A tampered or foreign cursor is **400**.

**Authorization at send time.** Each read recomputes what the caller may read, as `GET /v1/changes` does. A change to a node the caller cannot read is never sent; once a share is revoked or a member leaves a drive, later changes there stop at the next read. Only IDs and changed fields are sent, never file content.

**Delivery.** A commit on any API node wakes every node through the [event bus](../operations.md#event-bus); a woken stream reads at most every 250 ms, so a burst of commits arrives together. Without a wake-up a stream still reads every 5 seconds, so a lost notification only delays a change.

**Limits.** One user holds at most `changes.watch_max_streams_per_principal` (10 by default) streams on one API node; one more is **429** `rate_limited` with `Retry-After: 5`. A node that does not serve the stream answers **503** `unavailable`.

**Browsers.** `EventSource` cannot send an `Authorization` header, so browser clients should read the stream with `fetch`. Cross-origin, CORS allows `Last-Event-ID`.

The web app, the CLI, the MCP server and the TUI keep polling `GET /v1/changes` for now; they can switch with no server change, since the cursors are the same.

### Example

```bash
API=${RUSTDRIVE_URL:-http://127.0.0.1:8080}
curl -N -H "Authorization: Bearer $RUSTDRIVE_TOKEN" "$API/v1/changes/watch?kinds=file.created,file.renamed"
```
