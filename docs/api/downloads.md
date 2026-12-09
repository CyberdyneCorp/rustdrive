# Downloads

`GET /v1/files/{fileId}/content` streams a file's plaintext; `?versionId=` selects an older version. Content is fetched from blob storage and decrypted on the serving node, segment by segment: memory stays bounded whatever the file size, and clients are never redirected to blob storage.

## Access

- Needs the `rustdrive:read` scope and read access to the file. A caller who cannot read it gets **404**, and the denial is audited ([authz](../authz.md)).
- Folders and shortcuts have no content (**400**). A `versionId` of another file is **404**.
- Content whose blob or tenant key was shredded answers **410** `content_destroyed`.

## Response headers

| Header | Value |
| --- | --- |
| `ETag` | The version: it changes with the content and only with it (a rename keeps it) |
| `Content-Length` | Bytes in this response |
| `Content-Type` | The version's MIME type |
| `Content-Disposition` | `attachment; filename*=UTF-8''<name>` |
| `Accept-Ranges` | `bytes` |
| `Cache-Control` | `private, no-cache` |
| `X-Content-Type-Options` | `nosniff` |

A **304** carries the same `ETag` and `Cache-Control`. `HEAD` answers the headers a `GET` would (status, `Content-Length` and `Content-Range` included) from metadata alone, without reading blob storage.

## Ranges

- One range per request: `bytes=a-b`, `bytes=a-` or `bytes=-n` (the last `n` bytes). The answer is **206** with `Content-Range: bytes a-b/size`. An end past the content is clamped; a suffix longer than the content selects all of it.
- A range that selects nothing (starting at or past the end, `bytes=-0`, any range of an empty file) answers **416** with `Content-Range: bytes */size`.
- A `Range` this server does not serve (several ranges, another unit, a malformed value) is ignored: the answer is the whole content with **200**.
- Only the encrypted segments that overlap the range are fetched and decrypted.

## Conditional requests

- `If-None-Match` matching the current `ETag` answers **304** without reading blob storage. `If-Match` follows the [API conventions](conventions.md#etags-and-conditional-requests).
- `If-Range` with the current `ETag` (strong comparison) keeps the range. Any other value, including an old `ETag` after a new version was uploaded or a date, sends the whole current content with **200**, so a resumed download never mixes versions.

## Integrity

Every segment is authenticated before any of its bytes are sent. When a stored segment fails authentication the response is aborted at that segment: the connection is closed before `Content-Length` bytes arrive, so the client sees a failed transfer, never a truncated success. The server logs the failure as an `integrity` error.

## Metrics

`rustdrive_download_bytes_total{interface}` on the [metrics endpoint](../operations.md#metrics) counts plaintext bytes sent by this node, by interface (`api` for this endpoint, `share` for share links); `rate()` over it gives the download throughput in bytes per second.
