# Annotations

An annotation is a note pinned to a place in one version of a file: a range of text, a box on a page, or a span of audio or video. The code is in `crates/application/src/usecases/annotations/` and `crates/interfaces/http/src/routes/annotations.rs`; the spec is `annotations` (phase 3, design D-3.5). The Rust client (`crates/client`) wraps every route.

| Request | Who | Use |
| --- | --- | --- |
| `GET /v1/files/{fileId}/annotations` | `rustdrive:read`, `read` on the file | The file's annotations, oldest first |
| `POST /v1/files/{fileId}/annotations` | `rustdrive:write`, `comment` on the file | Annotate the file's current version (**201**) |
| `GET /v1/files/{fileId}/annotations/{annotationId}` | `rustdrive:read`, `read` on the file | One annotation |
| `PATCH /v1/files/{fileId}/annotations/{annotationId}` | `rustdrive:write`, `comment` on the file | Edit the body (the author only), resolve or reopen (any commenter) |
| `DELETE /v1/files/{fileId}/annotations/{annotationId}` | `rustdrive:write`; the author with `comment`, or anyone with `manage` | Delete (**204**) |

Access follows the usual rule ([authz](../authz.md)): without read access to the file the answer is **404**, with read but not the access the operation needs it is **403**. A viewer can read annotations but not add them; a commenter can add, resolve and reopen them, edit the body of their own, and delete their own; a manager can delete anyone's. An annotation of another file, or of another tenant, answers **404** like one that does not exist.

Annotations attach to files only: a folder or a shortcut answers **400** `invalid_request`. While a file is in the trash its annotations can be read but not changed (**409** `conflict`); restoring the file makes them editable again. Deleting the file for good deletes its annotations.

## Anchors

The `anchor` names where the annotation points. Coordinates of a box are normalized to the page, so they do not depend on the zoom level or the rendered size.

| `type` | Fields | Rules |
| --- | --- | --- |
| `text_range` | `start`, `end`: character offsets | Whole numbers, `start <= end` |
| `bbox` | `page` (from 1; 1 for an image), `x`, `y`, `w`, `h` | Numbers from 0 to 1, `w` and `h` above 0, the box inside the page (`x + w <= 1`, `y + h <= 1`) |
| `time_range` | `start_ms`, `end_ms`: milliseconds | Whole numbers, `start_ms <= end_ms` |

An unknown type, a missing or mistyped field, a range that ends before it starts, or a box outside the page answers **422** `invalid_anchor`, with the reason in `detail`. Unknown members are ignored and not stored.

## Body

The `body` is the client's JSON object (text, color, shape...), stored and returned exactly as given. Anything but an object answers **400** `invalid_request`; an object larger than 32 KiB, serialized, answers **413** `payload_too_large`. The server does not sanitize it: clients render it as text (the web app renders Markdown with raw HTML disabled).

## Versions

An annotation records `versionId`, the file's current version when it was made. Uploading or restoring a version never moves or deletes annotations: every listed annotation carries `onCurrentVersion`, computed when it is read, so a client can mark those made on an older version. Deleting the annotated version leaves the annotation in place with `onCurrentVersion: false`.

`GET /v1/files/{fileId}/annotations` takes:

| Parameter | Meaning |
| --- | --- |
| `versionId` | Only annotations made on this version |
| `resolved` | `true` for resolved annotations only, `false` for open ones only |
| `pageSize` | 1 to 1000, default 100 |
| `pageToken` | The previous page's `nextPageToken`; it only continues the same file with the same `versionId` and `resolved` (**400** otherwise) |

## Editing, resolving and reopening

`PATCH` takes `body` and `resolved`, both optional; absent ones stay unchanged.

- `body`: the author only (**403** for anyone else, also for a manager, recorded as an `authz.denied` audit event with `operation: annotation.edit_body`). The answer carries `editedAt`.
- `resolved: true` records `resolution: {resolvedBy, resolvedAt}`; `resolved: false` removes it. Resolving a resolved annotation, or reopening an open one, changes nothing.

A request that changes nothing writes nothing and answers the annotation as it is.

## Events

Each change writes one event in the same transaction, visible in the change feed to everyone who can read the file ([changes](changes.md)): `annotation.created`, `annotation.updated` (a new body), `annotation.resolved`, `annotation.reopened` and `annotation.deleted`. A request that edits and resolves writes `annotation.updated` then `annotation.resolved`. Their `fields` are `annotation_id`, `version_id` and `anchor_type`; the body is never in an event. `annotation.deleted` is always audited; the others are audited like `file.updated`.

## Example

Annotate a file, upload a second version, resolve and reopen the annotation, and delete it. `scripts/smoke/annotations.sh` runs exactly this block against a server and checks that it prints the output below; the CI `smoke` job runs it on every pull request.

<!-- smoke:annotations:begin -->
```bash
API=${RUSTDRIVE_URL:-http://127.0.0.1:8080}
AUTH="Authorization: Bearer $RUSTDRIVE_TOKEN"
JSON="Content-Type: application/json"

# 1. A file in the personal drive, and the change-feed position before any annotation.
root=$(curl -fsS -H "$AUTH" "$API/v1/drives" | jq -r '.drives[] | select(.kind == "personal") | .rootId')
file=$(printf 'Quarterly numbers, final.\n' | curl -fsS -H "$AUTH" --data-binary @- \
  "$API/v1/files?uploadType=media&parentId=$root&name=annotated-$$.txt" | jq -r .id)
cursor=$(curl -fsS -H "$AUTH" "$API/v1/changes/start-cursor" | jq -r .cursor)

# 2. Annotate "numbers" on the current version. A reversed range is 422 invalid_anchor.
note=$(curl -fsS -H "$AUTH" -H "$JSON" "$API/v1/files/$file/annotations" \
  -d '{"anchor":{"type":"text_range","start":10,"end":17},"body":{"text":"which quarter?"}}')
echo "$note" | jq -c '{anchor, body, onCurrentVersion}'
id=$(echo "$note" | jq -r .id)
curl -sS -H "$AUTH" -H "$JSON" "$API/v1/files/$file/annotations" \
  -d '{"anchor":{"type":"time_range","start_ms":5000,"end_ms":1000},"body":{}}' | jq -r .code

# 3. A second version: the annotation stays, made on an older version.
printf 'Q3 numbers, final.\n' | curl -fsS -o /dev/null -H "$AUTH" --data-binary @- \
  "$API/v1/files?uploadType=media&fileId=$file"
curl -fsS -H "$AUTH" "$API/v1/files/$file/annotations" \
  | jq -c '.annotations[] | {body, onCurrentVersion}'

# 4. Resolve it: it leaves the open list. Then reopen it with a new body.
curl -fsS -X PATCH -H "$AUTH" -H "$JSON" "$API/v1/files/$file/annotations/$id" \
  -d '{"resolved":true}' | jq -c '{resolved: (.resolution != null)}'
curl -fsS -H "$AUTH" "$API/v1/files/$file/annotations?resolved=false" | jq '.annotations | length'
curl -fsS -X PATCH -H "$AUTH" -H "$JSON" "$API/v1/files/$file/annotations/$id" \
  -d '{"resolved":false,"body":{"text":"Q3, thanks"}}' \
  | jq -c '{body, resolved: (.resolution != null), edited: (.editedAt != null)}'

# 5. Delete it, then read the annotation events from the change feed: ids, never bodies.
curl -fsS -o /dev/null -w '%{http_code}\n' -X DELETE -H "$AUTH" \
  "$API/v1/files/$file/annotations/$id"
curl -fsS -H "$AUTH" "$API/v1/changes?cursor=$cursor" | jq -c --arg id "$id" \
  '.changes[] | select(.kind | startswith("annotation.")) | [.kind, .fields.annotation_id == $id, .fields.body]'
```
<!-- smoke:annotations:end -->

It prints:

<!-- smoke:annotations-output:begin -->
```text
{"anchor":{"type":"text_range","start":10,"end":17},"body":{"text":"which quarter?"},"onCurrentVersion":true}
invalid_anchor
{"body":{"text":"which quarter?"},"onCurrentVersion":false}
{"resolved":true}
0
{"body":{"text":"Q3, thanks"},"resolved":false,"edited":true}
204
["annotation.created",true,null]
["annotation.resolved",true,null]
["annotation.updated",true,null]
["annotation.reopened",true,null]
["annotation.deleted",true,null]
```
<!-- smoke:annotations-output:end -->
