# Share links

A share link opens a file or folder to anyone holding its URL, without an account. The code is in `crates/application/src/usecases/links/` and `crates/interfaces/http/src/routes/{links,share_public}.rs`; the spec is `share-links` (phase 2). The Rust client (`crates/client`) wraps every route.

| Request | Who | Use |
| --- | --- | --- |
| `POST /v1/files/{fileId}/links` | `rustdrive:write`, `manage` on the node | Create a link; the only answer that holds its token |
| `GET /v1/files/{fileId}/links` | `rustdrive:read`, `manage` on the node | The node's links, newest first, revoked ones included |
| `DELETE /v1/links/{linkId}` | `rustdrive:write`, `manage` on the linked node | Revoke a link |
| `GET /v1/s/{token}` | anyone with the token | The linked node, or a node inside it, with one page of children |
| `GET /v1/s/{token}/content` | anyone with the token | Download a file of the link; counts against the download cap |
| `GET /v1/s/{token}/thumbnail` | anyone with the token | A file's thumbnail, on a link without a download cap; not a download |

Managing links follows the usual access rule ([authz](../authz.md)): without read access to the node the answer is **404**, with read but not `manage` it is **403**.

## Creating a link

`POST /v1/files/{fileId}/links` takes:

| Field | Meaning |
| --- | --- |
| `role` | `view`, `comment` or `edit`: what the link lets its holder do |
| `expiresAt` | Optional RFC 3339 time, in the future. With `links.max_expiry_days` set it may not be later, and a link without one expires after that many days |
| `password` | Optional, 1 to 1024 printable ASCII characters (`0x20` to `0x7E`), with no space at either end, so the `Rustdrive-Link-Password` header can carry it back unchanged; anything else is **400** `invalid_request`. Stored as an Argon2id hash only |
| `maxDownloads` | Optional, at least 1: downloads through the link before it stops working |

The answer is **201** with `link` (the settings, as listed), `token` (32 random bytes, base64url, 43 characters) and `url` (`<links.public_base_url>/s/<token>`, or `/s/<token>` without a base URL). Copy the URL now: only the token's SHA-256 is stored, and no other answer, event or log line contains the token. A trashed node gets no link (**409** `conflict`). Creating a link writes an audited `link.created` event.

## Opening a link

`GET /v1/s/{token}` needs no bearer token. It resolves the token locally, from the link's row and the tree, without asking the ReBAC graph, except for one check: the link's creator must still hold `manage` on the linked node. The answer (`Cache-Control: no-store`) holds the link's `role`, `rootId` (the linked node), `node` (the node asked for), one page of `children` for a folder, `nextPageToken`, `downloadsLeft` and `expiresAt`. Nodes carry only their id, name, kind, MIME type, size, modification time and `hasThumbnail` ([thumbnails](#thumbnails)), which is false for every node of a link with a download cap.

- `?nodeId=` opens a node inside the linked folder: the linked node or any live descendant. Anything else (an ancestor, a sibling, another drive, a trashed or quarantined node) answers **404**, as if it did not exist.
- `?pageSize=` (1 to 1000, default 100) and `?pageToken=` page the children; a page token only continues the folder that issued it.

The checks run in this order, and the first failing one answers:

| Answer | When |
| --- | --- |
| **429** `rate_limited` | The client opened too many unknown or gone tokens (`links.failed_opens_per_minute`), or too many wrong passwords were sent for this link, by this client (`links.password_attempts_per_minute`) or by all clients together (`links.link_password_attempts_per_minute`). `Retry-After` says when to try again |
| **503** `unavailable` | Too many password checks are running in the process (`links.max_concurrent_password_checks`); `Retry-After: 1` |
| **404** `not_found` | No link has this token, or the path segment is not a 43-character base64url token. On a sharded installation also a revoked link (see below) |
| **410** `link_gone` | The link is revoked (single-database installations), expired or out of downloads |
| **401** `password_required` | The link has a password and the `Rustdrive-Link-Password` header is missing or wrong. No `WWW-Authenticate` challenge is sent |
| **410** `link_gone` | The linked node is in the trash, or the link's creator no longer holds `manage` on it |
| **503** `unavailable` | The creator check could not be answered (Pyloros down or over its limits); never an allow |
| **404** `not_found` | `nodeId` is outside the link |

No error answer contains node data.

**Passwords.** Wrong passwords are counted per link and client, and per link from every client together. Past `links.password_attempts_per_minute` (10) for a client, or `links.link_password_attempts_per_minute` (100) for the link, the answer is **429** until the minute passes, even for the right password, so further guesses teach nothing. An attempt is counted when it arrives, before its password is checked, so guesses sent at once cannot pass the limit together; a right password is not counted. The per-link limit stops guessing from many addresses, at the cost that a guesser can block the link for a minute at a time.

**Probing.** Unknown, gone and wrong-password answers take the same time: each pays one Argon2id verification (a wrong password its real one, the others one against a fixed hash). A missing password pays none: its 401 already tells the link exists. Unknown and gone tokens count against `links.failed_opens_per_minute` (30) per client, when they arrive; past it every open from that client answers **429**, valid tokens included. A 503 (the creator check could not be answered) is not a failed open. Argon2id runs are bounded per process (`links.max_concurrent_password_checks`); past the bound the answer is **503** at once.

**Client address.** The per-client limits use the peer address, or, behind a reverse proxy listed in `api.trusted_proxies`, the right-most `X-Forwarded-For` entry that is not a trusted proxy ([operations](../operations.md#rate-limits)). An IPv6 client is its /64 network. Logs record the route template (`/v1/s/{token}`), never the token, and the password header is redacted.

**Deleted nodes.** A link goes with its node: once the trash purge deletes the node for good, the link no longer exists and its token answers **404**.

## Downloading

`GET /v1/s/{token}/content` streams the current version of the linked file, or of the file `?nodeId=` names inside a linked folder, with the headers of an ordinary download ([downloads](downloads.md)), except that it sends `Accept-Ranges: none` and `Cache-Control: no-store`: ranges and conditional requests are not served through links, and a `Range` header gets the whole file with 200. It resolves the link exactly like an open, opens the content, then counts the download (so a storage failure costs no download): the download that would exceed `maxDownloads` answers **410** `link_gone`, also when two downloads race for the last one. A folder answers **400** `invalid_request`. Every download writes an audited `link.downloaded` event (link id, node, client address, time) that is never in the change feed.

## Thumbnails

`GET /v1/s/{token}/thumbnail` answers the thumbnail of the linked file, or of the file `?nodeId=` names inside a linked folder, like the signed-in route ([files](files.md#thumbnails)): **200** with the JPEG, **202** with `Retry-After: 1` while it is being made, **404** `no_thumbnail` for a file without one, **410** `content_destroyed` after a shred, **400** `invalid_request` for a folder. It resolves the link exactly like an open: password (**401**), expiry and revocation (**410**), the creator's access (**410**) and the subtree (**404**) apply in the same order.

- **A link with a download cap shows no thumbnail**: `hasThumbnail` is false on its nodes, and the route answers **404** `no_thumbnail`. A 512-pixel picture of a photo or a scanned page is a usable copy that would not count against the cap.
- **A view is not a download**: it does not count against anything and writes no audit entry, so opening a folder of 100 photos writes nothing.
- **Nothing stores it**: `Cache-Control: no-store` and no `ETag`, so no conditional requests through links. `X-Content-Type-Options: nosniff` as on every thumbnail.

## Managing links

`GET /v1/files/{fileId}/links` lists the node's links with `role`, `expiresAt`, `hasPassword`, `maxDownloads`, `downloads`, `createdBy`, `createdAt` and `revokedAt`. `DELETE /v1/links/{linkId}` revokes a link (**204**) and writes an audited `link.revoked` event; the next use of its token answers **410** on every node, since every open reads the link's row (a single-database installation; a sharded one answers the unknown-token **404**, see below). Revoking a revoked link changes nothing.

**Sharded installations.** Every node finds a token's shard in the catalog's routing keys: creating a link reserves its token hash there before the link is stored, and revoking releases it. A revoked token is therefore unknown to the catalog and answers the **404** of a token never issued, byte for byte, after the same failed-open limit and padding ([sharding](../ops/sharding/README.md)). The shard holding the token re-checks that the link belongs to the tenant the catalog names; a route naming another tenant gets the same 404.

Links never touch the ReBAC graph and grant no access through it: a link holder is anonymous, and `GET /v1/files/...` answers them **401**.

## Example

Share a folder holding one file with a password and a single download, open it, download the file, and see the link answer 410 afterwards. `scripts/smoke/links.sh` runs exactly this block against a server and checks that it prints the output below; the CI `smoke` job runs it on every pull request.

<!-- smoke:links:begin -->
```bash
API=${RUSTDRIVE_URL:-http://127.0.0.1:8080}
AUTH="Authorization: Bearer $RUSTDRIVE_TOKEN"
JSON="Content-Type: application/json"
PASSWORD="Rustdrive-Link-Password: open sesame"

# 1. A folder in the personal drive, with one file in it.
root=$(curl -fsS -H "$AUTH" "$API/v1/drives" | jq -r '.drives[] | select(.kind == "personal") | .rootId')
folder=$(curl -fsS -H "$AUTH" -H "$JSON" "$API/v1/files" \
  -d "{\"kind\":\"folder\",\"name\":\"Link demo $$\",\"parentId\":\"$root\"}" | jq -r .id)
printf 'hello through a link' | curl -fsS -o /dev/null -H "$AUTH" --data-binary @- \
  "$API/v1/files?uploadType=media&parentId=$folder&name=hello.txt"

# 2. A view link with a password and one download. Its token is in this answer only.
link=$(curl -fsS -H "$AUTH" -H "$JSON" "$API/v1/files/$folder/links" \
  -d '{"role":"view","password":"open sesame","maxDownloads":1}')
token=$(echo "$link" | jq -r .token)

# 3. Without the password: 401 password_required. With it: the folder and its children.
curl -sS "$API/v1/s/$token" | jq -r .code
share=$(curl -fsS -H "$PASSWORD" "$API/v1/s/$token")
echo "$share" | jq -c '{role, children: [.children[].name], downloadsLeft}'

# 4. Download the file, then try again: the cap is reached, 410 link_gone.
file=$(echo "$share" | jq -r '.children[0].id')
curl -fsS -H "$PASSWORD" "$API/v1/s/$token/content?nodeId=$file"; echo
curl -sS -H "$PASSWORD" "$API/v1/s/$token/content?nodeId=$file" | jq -r .code

# 5. The owner's list shows the download and never the token; then revoke the link.
curl -fsS -H "$AUTH" "$API/v1/files/$folder/links" \
  | jq -c '.links[] | {role, hasPassword, downloads, maxDownloads, token}'
curl -fsS -X DELETE -H "$AUTH" "$API/v1/links/$(echo "$link" | jq -r .link.id)"
curl -sS -o /dev/null -w '%{http_code}\n' -H "$PASSWORD" "$API/v1/s/$token"
```
<!-- smoke:links:end -->

It prints:

<!-- smoke:links-output:begin -->
```text
password_required
{"role":"view","children":["hello.txt"],"downloadsLeft":1}
hello through a link
link_gone
{"role":"view","hasPassword":true,"downloads":1,"maxDownloads":1,"token":null}
410
```
<!-- smoke:links-output:end -->
