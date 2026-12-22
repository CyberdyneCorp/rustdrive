# Uploading and downloading files

File content goes up in one of two ways and comes down in one:

| Request | Scope | Use |
| --- | --- | --- |
| `POST /v1/files?uploadType=media` | `rustdrive:write` | Simple upload: the request body is the whole file, at most `upload.simple_max_bytes` (32 MiB) |
| `POST /v1/uploads`, `HEAD` / `PATCH` / `DELETE /v1/uploads/{uploadId}` | `rustdrive:write` | Resumable upload (tus 1.0 with `creation` and `termination`), at most `upload.max_bytes` (1 TiB) |
| `GET` / `HEAD /v1/files/{fileId}/content` | `rustdrive:read` | Download, with `Range` and conditional requests |
| `GET /v1/files/{fileId}/thumbnail` | `rustdrive:read` | A small JPEG of a picture's current version ([below](#thumbnails)) |

The upload code is in `crates/application/src/usecases/upload/` and `crates/interfaces/http/src/routes/{files_upload,uploads}.rs`, downloads in `crates/application/src/usecases/download/` and `routes/content.rs`. The specs are `file-upload` and `file-download`. The Rust client (`crates/client`) wraps all of it: `upload_file`, `create_upload`, `upload_offset`, `append_chunk`, `terminate_upload`, `download`, `file_thumbnail`.

## Simple upload

`POST /v1/files?uploadType=media` with the file as the body. Its `Content-Type` becomes the file's MIME type (`application/octet-stream` when absent). The query names the target:

- `parentId` and `name`: a new file in that folder. A name already used in the folder answers **409** `name_conflict`.
- `fileId`: a new version of that file.

The answer is **201** with the file as JSON (`id`, `name`, `size`, `etag`, `currentVersionId`, ...). A body over the limit answers **413** and points to resumable uploads. Simple uploads take no `Idempotency-Key`: send the same content again and the tenant's deduplication stores it once.

## Resumable upload (tus)

1. `OPTIONS /v1/uploads` advertises `Tus-Version`, `Tus-Extension`, `Tus-Max-Size` and `Rustdrive-Chunk-Multiple` (5 MiB).
2. `POST /v1/uploads` with `Tus-Resumable: 1.0.0`, `Upload-Length` and `Upload-Metadata` (comma-separated `key base64(value)` pairs: `parentId` and `name`, or `fileId`; optionally `mimeType`) answers **201** with `Location: /v1/uploads/{uploadId}`.
3. `PATCH` the upload with `Upload-Offset` and `Content-Type: application/offset+octet-stream`. Every chunk but the last must be a multiple of `Rustdrive-Chunk-Multiple`. The answer is **204** with the new `Upload-Offset`. A wrong offset answers **409** `offset_mismatch`; a second `PATCH` while a chunk is still streaming answers **409** `conflict`.
4. After an interruption, `HEAD` the upload: `Upload-Offset` says where to continue. Any API node can take the next chunk, because the upload's state is in PostgreSQL.
5. The final chunk commits the file. Its answer, and every later `HEAD`, carries `Rustdrive-File-Id`.

`DELETE` abandons an upload; unfinished uploads are removed after `upload.expiry_hours` (24). Another user's upload answers **404**. How chunks are leased, staged and committed is described in [operations.md](../operations.md).

## Storage quotas

An upload, a new version, the creation of a resumable upload (for its `Upload-Length`), a copy and a version restore add stored bytes. One that would take the organization past its limit, or the caller past their cap, answers **507** `quota_exceeded` and stores nothing:

```json
{"status": 507, "code": "quota_exceeded", "detail": "the organization's storage limit is reached: 1 of 25 bytes free, 6 needed",
 "scope": "tenant", "limitBytes": 25, "usedBytes": 24, "requiredBytes": 6}
```

`scope` is `tenant` or `user`, `usedBytes` includes the pending bytes of unfinished resumable uploads, and `requiredBytes` is the write's size. A simple upload with a `Content-Length` is refused before its body is read. Chunks of a resumable upload whose creation succeeded are never refused: its bytes were reserved. An anonymous upload to a file request answers **507** without figures. Reading, moving, sharing, trashing and deleting keep working at the limit; see [storage quotas](../quotas.md) and [storage usage](usage.md).

## Download

`GET /v1/files/{fileId}/content` streams the current version (`?versionId=` for an older one) with an `ETag` that changes with the content only. `Range: bytes=a-b` answers **206** with `Content-Range`; a range that selects nothing answers **416**. `If-Range` with the current `ETag` keeps the range, so a resumed download never mixes two versions. All the rules are in [downloads.md](downloads.md).

## Thumbnails

`GET /v1/files/{fileId}/thumbnail` answers a JPEG of the file's current version, at most 512 pixels on its longer side, upright and without the original's metadata (EXIF, GPS). JPEG, PNG, WebP and GIF (first frame) files get one, decided from their content. Every file carries `hasThumbnail`, in `GET /v1/files/{fileId}`, listings, search results, uploads and the other answers holding a file: true when thumbnails are on and the file's declared type (or, for a generic type such as `application/octet-stream`, its extension) and size qualify. It promises an attempt, not a picture; ask only for files where it is true. How pictures are made, the limits and the sandbox are in [thumbnails.md](../thumbnails.md). The code is in `crates/application/src/usecases/thumbnails/` and `crates/interfaces/http/src/routes/thumbnails.rs`.

| Answer | When |
| --- | --- |
| **200** | The picture: `Content-Type: image/jpeg`, `X-Content-Type-Options: nosniff`, `Cache-Control: private, no-cache` and an `ETag` |
| **202** | Nothing is ready yet: the request queued the job that makes it (one per content, however many ask). `Retry-After: 1` and `Cache-Control: no-store`, no body. Ask again after `Retry-After` |
| **304** | `If-None-Match` names the current `ETag`. Answered after the access check and without reading blob storage |
| **403** `insufficient_scope` | The token lacks `rustdrive:read` |
| **404** `not_found` | No such file, or the caller may not read it (audited as a denial, like a download). Also when a browser revalidates a stored copy after its access was revoked: never 304 |
| **404** `no_thumbnail` | A readable file without one: `hasThumbnail` is false, the decoder refused the picture (damaged, too large, not a picture), a failed attempt is within its hour, or thumbnails are off |
| **410** `content_destroyed` | The content's key was shredded |

The `ETag` names the version and the size, never the stored content, so two files with identical content have different tags. `Cache-Control: private, no-cache` lets a browser keep a copy but makes it ask again on each use, and keeps shared caches from storing it, so access is re-checked every time. A trashed file answers like its download. Ordinary views are not audited, and nothing about thumbnails reaches the change feed, its watch streams, webhooks, S3 or WebDAV listings.

## AI insights

Every file carries `canDescribe`: whether the caller may ask for its AI insights. Asking, reading and deleting are in [insights.md](insights.md).

## Examples

`scripts/smoke/files.sh` runs exactly the `bash` blocks of this section, in order, against a server and compares what they print with the output shown at the end, so the examples stay correct. They need `curl`, `jq`, `base64`, `dd` and `cmp`, and a token with the `rustdrive:read` and `rustdrive:write` scopes in `RUSTDRIVE_TOKEN`.

<!-- smoke:files:begin -->
Set up, and find the root folder of your personal drive (uploads need a parent folder):

```bash
API=${RUSTDRIVE_URL:-http://127.0.0.1:8080}
AUTH="Authorization: Bearer $RUSTDRIVE_TOKEN"
TUS="Tus-Resumable: 1.0.0"
# The value of a response header, from `curl -D -` or `curl -I` output (lowercase name).
header() { tr -d '\r' | awk -v name="$1:" 'tolower($1) == name { sub(/^[^:]*: */, ""); print }'; }

root=$(curl -fsS -H "$AUTH" "$API/v1/drives" | jq -r '.drives[] | select(.kind == "personal") | .rootId')
```

Upload a small file, then a second version of it:

```bash
printf 'hello, rustdrive\n' > hello.txt
created=$(curl -fsS -H "$AUTH" -H "Content-Type: text/plain" --data-binary @hello.txt \
  "$API/v1/files?uploadType=media&parentId=$root&name=hello.txt")
file=$(echo "$created" | jq -r .id)
echo "$created" | jq -r '"\(.name) \(.size) bytes"'

printf 'hello again\n' | curl -fsS -H "$AUTH" -H "Content-Type: text/plain" --data-binary @- \
  "$API/v1/files?uploadType=media&fileId=$file" | jq -r '"\(.name) \(.size) bytes"'
```

Upload 12 MiB resumably, in chunks of 5 MiB. The loop asks the server for the offset before every chunk, so after an interruption you simply run it again:

```bash
head -c 12582912 /dev/urandom > big.bin
size=$(wc -c < big.bin | tr -d ' ')
meta="parentId $(printf %s "$root" | base64),name $(printf %s big.bin | base64)"
upload=$API$(curl -fsS -o /dev/null -D - -X POST -H "$AUTH" -H "$TUS" \
  -H "Upload-Length: $size" -H "Upload-Metadata: $meta" "$API/v1/uploads" | header location)

while :; do
  offset=$(curl -fsS -I -H "$AUTH" -H "$TUS" "$upload" | header upload-offset)
  [ "$offset" -lt "$size" ] || break
  # The next 5 MiB from the offset (offsets are multiples of 5 MiB, so of 1 MiB).
  dd if=big.bin of=chunk.bin bs=1048576 skip=$((offset / 1048576)) count=5 2>/dev/null
  curl -fsS -o /dev/null -X PATCH -H "$AUTH" -H "$TUS" -H "Upload-Offset: $offset" \
    -H "Content-Type: application/offset+octet-stream" --data-binary @chunk.bin "$upload"
done
big=$(curl -fsS -I -H "$AUTH" -H "$TUS" "$upload" | header rustdrive-file-id)
curl -fsS -H "$AUTH" "$API/v1/files/$big" | jq -r '"\(.name) \(.size) bytes"'
```

Download it whole, then a range of the small file (now its second version):

```bash
curl -fsS -H "$AUTH" -o big.copy "$API/v1/files/$big/content"
cmp -s big.bin big.copy && echo "download matches"

curl -fsS -H "$AUTH" -H "Range: bytes=0-4" "$API/v1/files/$file/content"; echo
curl -fsS -o /dev/null -D - -H "$AUTH" -H "Range: bytes=0-4" "$API/v1/files/$file/content" \
  | header content-range
```

Resume an interrupted download: ask for the rest with `If-Range`, so a new version in between sends the whole file (200) instead of a mismatched tail:

```bash
etag=$(curl -fsS -I -H "$AUTH" "$API/v1/files/$big/content" | header etag)
curl -fsS -H "$AUTH" -H "Range: bytes=0-2999999" -o partial.bin "$API/v1/files/$big/content"
curl -fsS -H "$AUTH" -H "Range: bytes=$(wc -c < partial.bin | tr -d ' ')-" -H "If-Range: $etag" \
  "$API/v1/files/$big/content" >> partial.bin
cmp -s big.bin partial.bin && echo "resumed download matches"
```
<!-- smoke:files:end -->

They print:

<!-- smoke:files-output:begin -->
```text
hello.txt 17 bytes
hello.txt 12 bytes
big.bin 12582912 bytes
download matches
hello
bytes 0-4/12
resumed download matches
```
<!-- smoke:files-output:end -->

The same steps with the Rust client are in `crates/bin/rustdrive/tests/resumable_5gb.rs`, which uploads 5 GiB through one API node, kills it in the middle of a chunk, and finishes through another (the nightly workflow).
