# API conventions

Rules every `/v1` endpoint follows. The code lives in `crates/interfaces/http/src/conventions/`; the spec is `api-conventions`.

## Errors

Every error is `application/problem+json` (RFC 9457) with `type`, `title`, `status` and a stable `code` (`not_found`, `precondition_failed`, `cursor_expired`, ...). Internal errors never carry their cause.

Some codes add one member to the problem:

| Code | Status | Member |
| --- | --- | --- |
| `invalid_query` | 400 | `offset`: the character in `q` where the search query goes wrong |
| `schema_violation` | 422 | `violations`: `[{"pointer": "/status", "message": "..."}]`, one per violation, each pointer an RFC 6901 JSON Pointer into the document (or into the schema, when registering one) |
| `invalid_mention` | 422 | `users`: the mentioned users who cannot read the file |

`invalid_anchor` (422) has no extra member; `detail` says what is wrong with the anchor.

`locked` (423) has no extra member: another user holds a WebDAV lock on the node, and REST writes honor it until it is released or expires.

`quota_exceeded` (507) refuses a write that would take the organization past its storage limit or the caller past their storage cap; nothing was stored, and it is not retryable until usage drops ([quotas](../quotas.md)). An anonymous file-request upload gets it without figures.

### Retryable 503s

These are temporary: retry the same request after `Retry-After` seconds. None of them is a denial, and none says anything about other organizations or where data is stored.

| Code | Status | Meaning |
| --- | --- | --- |
| `unavailable` | 503 | A dependency (the database, blob storage, the authorization service) is temporarily unavailable |
| `role_claims_missing` | 503 | The token carries no role claims; refresh it and retry |
| `tenant_moving` | 503, `Retry-After: 5` | The organization's data is being moved to another database and its writes are paused (phase 8). Reads keep working; the refused write did nothing. Moves are rare, operator-started and bounded (`move.max_fenced_seconds`) |
| `shard_unavailable` | 503, `Retry-After: 5` | The database that holds the organization's data is down or not ready (phase 8). Other organizations are unaffected; the request did nothing |

The S3 gateway answers all of them as `503 ServiceUnavailable` and WebDAV as `503` with `Retry-After`; MCP tools return a tool error with the code and `retryAfterSeconds`.

## Pagination

List endpoints take `pageSize` (1 to 1000, default 100) and `pageToken`, and return `nextPageToken` until the last page. A listing filtered by access can return fewer than `pageSize` items, or none, with a `nextPageToken` ([authz.md](../authz.md#listings)): only a missing `nextPageToken` ends it.

A page token is opaque. The server signs it with HMAC-SHA256 under `api.signing_key` and binds it to the caller's tenant and to the listing's query (for example the folder and `orderBy`, but not `pageSize`). A token used with another tenant, another query or after any change to its bytes answers **400** `invalid_request`. Tokens are valid for 24 hours; an expired one answers **410** `cursor_expired`, and the client starts the listing again.

Every api node must share `api.signing_key`, at least 32 bytes long; a shorter key stops the api role at startup (see [operations](../operations.md#settings)). Without it, each process signs with a random key, so tokens fail on other nodes and after a restart.

Handlers use `PageTokens` (an extractor) with a `QueryBinding`:

```rust
let binding = QueryBinding::new("files.list").param("parentId", &parent.to_string());
let after = tokens.verify_opt(ctx.tenant, &binding, query.page_token.as_deref(), now)?;
// ... list ...
let next = page.next.map(|c| tokens.sign(ctx.tenant, &binding, &c, now)).transpose()?;
```

A repository cursor may be at most `MAX_CURSOR_LEN` (1024) bytes; `sign` answers an internal error for a longer one, since its token could never verify.

## Partial responses

Resource endpoints accept `fields`, a comma-separated list of top-level property names: `fields=id,name` returns only those properties. On a list the selection applies to each item, and the list's own properties such as `nextPageToken` are always present. Unknown names are ignored; a malformed list (empty names, characters other than letters, digits and `_`) answers 400. Handlers keep their typed DTO and call `Fields::respond` or `Fields::respond_items`.

A few properties are expansions: they cost extra reads, so they are returned only when `fields` names them, never for an absent `fields` or `*` (`Fields::names`). Files have two, `labels` (get, listing, search) and `metadata` (get only); see [search](search.md#expansions).

## ETags and conditional requests

Files and folders carry an `etag` property and an `ETag` header that change on every state change (`EntityTag::for_revision`). Tags hold visible ASCII only (`EntityTag::strong` refuses anything else).

- `GET` and `HEAD` with `If-None-Match` matching the current tag (weak comparison, or `*`) answer **304** with no body. A failing `If-Match` on a read answers **412**. Both are handled by middleware from the response's `ETag`.
- Updates (`PATCH`, `DELETE`, restore) honor `If-Match` with strong comparison: a stale tag answers **412** `precondition_failed` and changes nothing. The handler takes `IfMatch` and checks it against the current tag inside the transaction that applies the change.
- A malformed `If-Match` or `If-None-Match` answers 400.

## Idempotent creates

A `POST` with a JSON body may carry `Idempotency-Key` (1 to 255 visible ASCII characters). Keys are scoped to the tenant and the caller. A keyed request needs a token with the `write` or `admin` scope; a read-only token answers **403** `insufficient_scope`, even when a stored response exists.

- The first request reserves the key before it runs. A successful JSON response of at most 64 KiB is then stored for `api.idempotency_ttl_hours` (24 by default).
- A retry with the same key and the same method, path, query and body returns the stored status, body and headers (`ETag`, `Location`, `Content-Location`, `Cache-Control`, `Last-Modified`) without running again, with `Idempotent-Replayed: true`.
- A retry while the first request is still running answers **409** `conflict` with `Retry-After: 1`; the effect happens once.
- The same key with a different request answers **422** `idempotency_mismatch`.
- Error responses, non-JSON responses and responses over 64 KiB are not stored and free the key, so a failed request can be retried with its key.
- Simple uploads (`uploadType=media`) and tus requests (`/v1/uploads`) ignore the header (decision A14). So does `/v1/files/{fileId}/insights`, whose answers must not be stored ([insights.md](insights.md)).

The handler runs to completion and its response is stored even if the client disconnects. If the process dies mid-request, the reservation lapses after 5 minutes (`CLAIM_LEASE`) and the key can be used again. Expired keys and lapsed reservations are deleted by `IdempotencyStore::purge_expired`.

## Consistency tokens

When the server reads some data from a read replica (`database.replica_url`, see [scaling](../ops/scaling.md#read-replicas)), it hands out `X-Rustdrive-Consistency` tokens so that clients see their own writes. Without a replica no token is sent, and none is needed.

- A response to a request that wrote anything carries `X-Rustdrive-Consistency: e<epoch>:<lsn>` (`e1:16/B374D848`): the placement epoch of the caller's tenant, a decimal number from 1 that grows each time the tenant moves to another database shard, and the primary's WAL position after the write on that shard, written as PostgreSQL writes it: two hexadecimal numbers of 1 to 8 digits separated by `/`. Any method and status may carry it, including a `GET` that provisioned the caller's tenant, an error answer after a partial write, and a replayed `Idempotency-Key` request.
- The change feed carries one too, though it writes nothing: `GET /v1/changes` and `GET /v1/changes/start-cursor` in the header, and the live stream (`GET /v1/changes/watch`), whose headers are sent before any change, as a comment line `: consistency <token>` (`: consistency e1:16/B374D848`) before each batch of changes. A client that reloads a listing because the feed showed a change then sees that change. The web app and the Rust client's follower do this; a client that parses the stream itself should keep the comment's token like a header's.
- Send the latest token you have received, exactly as received, in the same header on later requests. Treat tokens as opaque; if you must order them, compare `(epoch, high, low)` as numbers, not as strings: a later epoch wins whatever its position, because positions of different shards do not compare. Keep one per client or browser tab. The web app (`apiFetch`) and the Rust client crate do this for you.
- Tokens without an epoch (`16/B374D848`, the form servers sent before tenant sharding) are still accepted for one release and read as epoch 1, the epoch every tenant starts at: they keep working for a tenant that never moved.
- A `GET` or `HEAD` with a token reads a replica that has caught up with it, or the primary once the server's wait (`database.replica_max_wait_ms`, 200 ms by default) has passed. Without a token it may read a replica that is a little behind (eventual consistency). A malformed token is ignored and the read goes to the primary, and so does a token whose epoch is not the tenant's current one (issued before the tenant moved, so its position is on another shard).
- Only folder listings, single-file reads, the trash, shared-with-me and metadata reads use the replica; every other read, every write and every authorization decision use the primary. Without a token, these reads can be up to the replication lag old: a file just moved, renamed, trashed or unshared can still show as it was, while access to the folder or file asked for is always decided on the primary. An upload still waiting for its virus scan is never listed, on the replica either.
- The token is not a credential and says nothing about who may read what. It is the WAL position of the tenant's database shard, shared by every tenant on that shard, so watching it grow tells a client roughly how much the tenants of that shard write, and nothing about what. The epoch tells a client that its tenant moved, and nothing about where.
- The header is in the CORS allow and expose lists, so a web app on another origin can read and send it. It is documented here rather than on each operation, so the OpenAPI document does not list it.
