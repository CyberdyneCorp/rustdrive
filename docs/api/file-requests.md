# File requests

A file request is an upload-only link to a folder: anyone holding its URL can drop files into the folder without an account, and sees nothing of what is already there. The code lives in `crates/application/src/usecases/file_requests/`, `crates/interfaces/http/src/routes/file_requests.rs` and `crates/interfaces/http/src/routes/request_public.rs`; the spec is `file-requests`.

## Managing requests

| Request | Scope | Who | Answer |
|---|---|---|---|
| `GET /v1/folders/{folderId}/requests?pageSize=&pageToken=` | `rustdrive:read` | write access to the folder | `{"requests": [...], "nextPageToken": "..."}`, newest first |
| `POST /v1/folders/{folderId}/requests` | `rustdrive:write` | write access to the folder | **201** `{"request": {...}, "url": "...", "token": "..."}` |
| `PATCH /v1/requests/{requestId}` | `rustdrive:write` | the creator (still with write access), or `manage` on the folder | the changed request |
| `DELETE /v1/requests/{requestId}` | `rustdrive:write` | as for `PATCH` | **204** |

- A caller who can read the folder but not write to it gets **403** `forbidden`; one who cannot read it gets **404**, as for any node.
- The listing shows every request on the folder to a caller with `manage` on it, and only their own requests to anyone else.
- The body of `POST` takes `title` (1 to 255 characters, required), `instructions` (up to 4000), `maxFileBytes`, `maxFiles`, `maxTotalBytes` (each at least 1; `maxFileBytes` at most `file_requests.max_file_bytes`), `allowedMimeTypes` (up to 50 entries such as `application/pdf` or `image/*`; empty or absent allows any type), `requireSignIn` and `expiresAt` (in the future). Any invalid field answers **400** `invalid_request`.
- `url` is `{file_requests.public_base_url}/r/{token}`, or the relative `/r/{token}` when the deployment sets no base URL. The token is 32 random bytes, base64url without padding. Only its SHA-256 is stored: **the create answer is the only place the token ever appears**, and no read returns it again. A lost URL means a new request.
- `PATCH` takes the same fields, all optional, plus `closed: true`. A closed request cannot be reopened (**400**); create a new one.
- Deleting a request revokes its URL. Files already uploaded stay in the folder.

Each change writes an always-audited event to the folder's change feed and audit log: `file_request.created`, `file_request.updated`, `file_request.closed` and `file_request.deleted`.

## Uploading through a request

These two routes need no bearer token: the token in the path is the credential.

| Request | Answer |
|---|---|
| `GET /v1/r/{token}` | `{"title", "instructions", "maxFileBytes", "maxFiles", "maxTotalBytes", "allowedMimeTypes", "requireSignIn", "expiresAt"}` |
| `POST /v1/r/{token}/uploads?name=...&uploaderName=...` | **201** `{"id", "size", "receivedAt"}` |

An upload is one `POST` whose body is the file's bytes, streamed, with no tus session. The answer is a receipt. Its `id` names the receipt, not the file: it opens nothing anywhere in the API.

- **Where files land.** Each uploader gets a subfolder of the request's folder, named after them and the day: `Ann (unverified) 2026-12-04` for an anonymous uploader, who must give `uploaderName` (1 to 100 characters; a name too long in bytes to fit the folder name, such as one of many non-Latin characters, is shortened), or the account's subject for a signed-in one. The same uploader on the same day reuses the folder. "(unverified)" marks a name nobody checked, so an anonymous upload never lands in a signed-in user's folder.
- **Names.** An upload never replaces anything. A name already taken in the subfolder, even by a file still being scanned, gets the next free suffix: `report.pdf`, `report (1).pdf`, `report (2).pdf`.
- **Signing in.** A bearer token is optional. When one is sent it must be valid (**401** otherwise, never treated as anonymous) and names the uploader. A request with `requireSignIn` answers **401** `unauthenticated` without one. The uploader needs no access to the folder: the file is created in the request owner's tenant on their behalf, and the uploader's identity is recorded with the upload.
- **Content.** The type is sniffed from the file's first bytes, never taken from the name. The declared `Content-Type` counts only for text with no signature. A disguised file, such as an executable named `invoice.pdf`, answers **415** `unsupported_media_type` when the request limits types.

| Answer | When |
|---|---|
| **404** `not_found` | the token is unknown, malformed or deleted; on a sharded installation also closed, since closing releases the token's routing key in the catalog. An upload with such a token passes the per-client upload limit first, like any upload |
| **410** `link_gone` | the request expired or was closed (single-database installations); the folder was trashed or deleted; or its creator lost write access to it |
| **401** `unauthenticated` | the request requires sign-in and no bearer token was sent, or the one sent is not valid |
| **413** `payload_too_large` | the file exceeds `maxFileBytes` (or the deployment's `file_requests.max_file_bytes`), or the request already holds `maxFiles` files or `maxTotalBytes` bytes; nothing is kept |
| **415** `unsupported_media_type` | the sniffed type is not in `allowedMimeTypes` |
| **429** `rate_limited` | more than `file_requests.uploads_per_minute` uploads from one client address (an IPv6 client is counted by its /64 network), or `file_requests.request_uploads_per_minute` into one request; `Retry-After` gives the seconds to wait |
| **503** | authorization could not be checked; nothing is kept, so retry later |

### Quarantine and scanning

Every upload is committed quarantined. Until the `virus_scan` job passes it, the file does not exist for anyone, the folder's owner included: listings, lookups and downloads skip it. A clean file then appears in the uploader's subfolder, and `file_request.upload_received` (request, file, name, size, uploader name, and whether the uploader signed in) reaches the change feed. An infected file is deleted with its upload record and never appears. A file deleted as infected, or by the quarantine sweep, stops counting toward `maxFiles` and `maxTotalBytes`. See [Virus scanning](../operations.md#virus-scanning) for the scanner and its limits.

### What a token cannot do

A request token opens exactly the two routes above. It cannot list, read, download, overwrite, rename, trash or delete anything. Used as a bearer token on any other route, it answers **401**. No other method or path under `/v1/r/{token}` exists, so they answer **404** or **405**.

## Example

Alice asks for receipts in a folder of her personal drive, and Ann, who has no account, sends one. `scripts/smoke/requests.sh` runs this block against a server and checks that it prints the output below. The CI `smoke` job runs it on every pull request, with the fake scanner that flags only the EICAR test file.

<!-- smoke:requests:begin -->
```bash
API=${RUSTDRIVE_URL:-http://127.0.0.1:8080}
AUTH="Authorization: Bearer $RUSTDRIVE_TOKEN"
JSON="Content-Type: application/json"

# 1. Alice makes a folder and a request on it. The answer holds the only copy of the token.
root=$(curl -fsS -H "$AUTH" "$API/v1/drives" | jq -r '.drives[] | select(.kind == "personal") | .rootId')
folder=$(curl -fsS -H "$AUTH" -H "$JSON" \
  -d "{\"name\":\"Receipts inbox\",\"parentId\":\"$root\",\"kind\":\"folder\"}" "$API/v1/files" | jq -r .id)
created=$(curl -fsS -H "$AUTH" -H "$JSON" \
  -d '{"title":"Receipts","maxFiles":5,"allowedMimeTypes":["application/pdf"]}' \
  "$API/v1/folders/$folder/requests")
token=$(echo "$created" | jq -r .token)
request=$(echo "$created" | jq -r .request.id)

# 2. Ann opens the link and uploads a PDF, with no account.
curl -fsS "$API/v1/r/$token" | jq -c '{title, maxFiles, allowedMimeTypes}'
printf '%%PDF-1.7\n%%%%EOF\n' > receipt.pdf
curl -fsS -H "Content-Type: application/pdf" --data-binary @receipt.pdf \
  "$API/v1/r/$token/uploads?name=receipt.pdf&uploaderName=Ann" | jq -c keys

# 3. An executable named like a PDF is refused: the type comes from the bytes.
{ printf 'MZ'; head -c 126 /dev/zero; } > invoice.pdf
curl -sS -o /dev/null -w '%{http_code}\n' --data-binary @invoice.pdf \
  "$API/v1/r/$token/uploads?name=invoice.pdf&uploaderName=Ann"

# 4. Alice sees Ann's folder at once, and the receipt once the scan has passed it.
sub=$(curl -fsS -H "$AUTH" "$API/v1/files?parentId=$folder" | jq -r '.files[0].id')
curl -fsS -H "$AUTH" "$API/v1/files/$sub" | jq -r '.name | sub(" [0-9-]+$"; "")'
for _ in $(seq 60); do
  names=$(curl -fsS -H "$AUTH" "$API/v1/files?parentId=$sub" | jq -c '[.files[].name]')
  [ "$names" != "[]" ] && break
  sleep 1
done
echo "$names"

# 5. The token is no credential for anything else.
curl -sS -o /dev/null -w '%{http_code}\n' -H "Authorization: Bearer $token" "$API/v1/files?parentId=$folder"

# 6. Alice closes the request; the link is gone.
curl -fsS -o /dev/null -X PATCH -H "$AUTH" -H "$JSON" -d '{"closed":true}' "$API/v1/requests/$request"
curl -sS -o /dev/null -w '%{http_code}\n' --data-binary @receipt.pdf \
  "$API/v1/r/$token/uploads?name=late.pdf&uploaderName=Ann"
```
<!-- smoke:requests:end -->

It prints:

<!-- smoke:requests-output:begin -->
```text
{"title":"Receipts","maxFiles":5,"allowedMimeTypes":["application/pdf"]}
["id","receivedAt","size"]
415
Ann (unverified)
["receipt.pdf"]
401
410
```
<!-- smoke:requests-output:end -->
