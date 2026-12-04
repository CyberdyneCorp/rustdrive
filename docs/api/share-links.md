# Share links

A share link opens a file or folder to anyone holding its URL, without an account. The code is in `crates/application/src/usecases/links/` and `crates/interfaces/http/src/routes/{links,share_public}.rs`; the spec is `share-links` (phase 2). The Rust client (`crates/client`) wraps every route.

| Request | Who | Use |
| --- | --- | --- |
| `POST /v1/files/{fileId}/links` | `rustdrive:write`, `manage` on the node | Create a link; the only answer that holds its token |
| `GET /v1/files/{fileId}/links` | `rustdrive:read`, `manage` on the node | The node's links, newest first, revoked ones included |
| `DELETE /v1/links/{linkId}` | `rustdrive:write`, `manage` on the linked node | Revoke a link |
| `GET /v1/s/{token}` | anyone with the token | The linked node, or a node inside it, with one page of children |
| `GET /v1/s/{token}/content` | anyone with the token | Download a file of the link; counts against the download cap |

Managing links follows the usual access rule ([authz](../authz.md)): without read access to the node the answer is **404**, with read but not `manage` it is **403**.

## Creating a link

`POST /v1/files/{fileId}/links` takes:

| Field | Meaning |
| --- | --- |
| `role` | `view`, `comment` or `edit`: what the link lets its holder do |
| `expiresAt` | Optional RFC 3339 time, in the future. With `links.max_expiry_days` set it may not be later, and a link without one expires after that many days |
| `password` | Optional, 1 to 1024 bytes. Stored as an Argon2id hash only |
| `maxDownloads` | Optional, at least 1: downloads through the link before it stops working |

The answer is **201** with `link` (the settings, as listed), `token` (32 random bytes, base64url, 43 characters) and `url` (`<links.public_base_url>/s/<token>`, or `/s/<token>` without a base URL). Copy the URL now: only the token's SHA-256 is stored, and no other answer, event or log line contains the token. A trashed node gets no link (**409** `conflict`). Creating a link writes an audited `link.created` event.

## Opening a link

`GET /v1/s/{token}` needs no bearer token. It resolves the token locally, from the link's row and the tree, without asking the ReBAC graph, except for one check: the link's creator must still hold `manage` on the linked node. The answer (`Cache-Control: no-store`) holds the link's `role`, `rootId` (the linked node), `node` (the node asked for), one page of `children` for a folder, `nextPageToken`, `downloadsLeft` and `expiresAt`. Nodes carry only their id, name, kind, MIME type, size and modification time.

- `?nodeId=` opens a node inside the linked folder: the linked node or any live descendant. Anything else (an ancestor, a sibling, another drive, a trashed or quarantined node) answers **404**, as if it did not exist.
- `?pageSize=` (1 to 1000, default 100) and `?pageToken=` page the children; a page token only continues the folder that issued it.

The checks run in this order, and the first failing one answers:

| Answer | When |
| --- | --- |
| **429** `rate_limited` | The client opened too many unknown or gone tokens (`links.failed_opens_per_minute`), or sent too many wrong passwords for this link (`links.password_attempts_per_minute`). `Retry-After` says when to try again |
| **404** `not_found` | No link has this token, or the path segment is not a 43-character base64url token |
| **410** `link_gone` | The link is revoked, expired or out of downloads |
| **401** `password_required` | The link has a password and the `Rustdrive-Link-Password` header is missing or wrong. No `WWW-Authenticate` challenge is sent |
| **410** `link_gone` | The linked node is in the trash, or the link's creator no longer holds `manage` on it |
| **503** `unavailable` | The creator check could not be answered (Pyloros down or over its limits); never an allow |
| **404** `not_found` | `nodeId` is outside the link |

No error answer contains node data.

**Passwords.** Wrong passwords are counted per link and client address. Past `links.password_attempts_per_minute` (10) the answer is **429** until the minute passes, even for the right password, so further guesses teach nothing. The limit is checked before the password, and only a wrong password counts.

**Probing.** Unknown, gone and wrong-password answers take the same time: each pays one Argon2id verification (a wrong password its real one, the others one against a fixed hash). Unknown and gone tokens count against `links.failed_opens_per_minute` (30) per client address; past it every open from that address answers **429**, valid tokens included.

**Client address.** The per-address limits use the peer address, or, behind a reverse proxy listed in `api.trusted_proxies`, the right-most `X-Forwarded-For` entry that is not a trusted proxy ([operations](../operations.md#rate-limits)). Logs record the route template (`/v1/s/{token}`), never the token, and the password header is redacted.

**Deleted nodes.** A link goes with its node: once the trash purge deletes the node for good, the link no longer exists and its token answers **404**.

## Downloading

`GET /v1/s/{token}/content` streams the current version of the linked file, or of the file `?nodeId=` names inside a linked folder, with the headers of an ordinary download ([downloads](downloads.md)); ranges and conditional requests are not served through links. It resolves the link exactly like an open, then counts the download: the download that would exceed `maxDownloads` answers **410** `link_gone`, also when two downloads race for the last one. A folder answers **400** `invalid_request`. Every download writes an audited `link.downloaded` event (link id, node, client address, time) that is never in the change feed.

## Managing links

`GET /v1/files/{fileId}/links` lists the node's links with `role`, `expiresAt`, `hasPassword`, `maxDownloads`, `downloads`, `createdBy`, `createdAt` and `revokedAt`. `DELETE /v1/links/{linkId}` revokes a link (**204**) and writes an audited `link.revoked` event; the next use of its token answers **410** on every node, since every open reads the link's row. Revoking a revoked link changes nothing.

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
