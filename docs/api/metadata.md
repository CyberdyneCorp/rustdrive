# Metadata

Every file and folder carries zero or more JSON documents, one per **namespace** (`legal.contract`, `ai.summary`, `hook.exif`). Users, upload hooks, and later S3 tags, WebDAV properties and MCP tools all write through the same store. The code is in `crates/application/src/usecases/metadata/` and `crates/interfaces/http/src/routes/metadata.rs`; the spec is `file-metadata` (phase 3). The Rust client (`crates/client`) wraps every route. Registering a JSON Schema for a namespace is described in [metadata schemas](metadata-schemas.md).

| Request | Who | Use |
| --- | --- | --- |
| `GET /v1/files/{fileId}/metadata/{namespace}` | `rustdrive:read`, `read` on the node | One namespace's document, with its `ETag` |
| `PUT /v1/files/{fileId}/metadata/{namespace}` | `rustdrive:write`, `write` on the node | Replace the document (create it when missing) |
| `PATCH /v1/files/{fileId}/metadata/{namespace}` | `rustdrive:write`, `write` on the node | Merge an RFC 7396 patch into it (`Content-Type: application/merge-patch+json`) |
| `DELETE /v1/files/{fileId}/metadata/{namespace}` | `rustdrive:write`, `write` on the node | Delete the document (**204**) |

Access follows the node ([authz](../authz.md)): without `read` the answer is **404**, with `read` but not `write` it is **403**. A quarantined node is **404** like a missing one, and a node in the trash keeps its documents readable but answers writes with **409** `conflict` until it is restored.

## Namespaces

A namespace is exactly two dot-separated lowercase segments, each a letter followed by letters, digits or `_`, at most 128 characters in all (`legal.contract`, `ai.summary`). Anything else (`legal`, `legal.contract.v2`, `Legal.contract`) is **400** `invalid_request`. Two segments keep search terms unambiguous: in `metadata.legal.contract.status` the first two segments after `metadata.` are the namespace, the rest a key path into the document.

Who may write a namespace depends on the writer, never on the interface:

| Namespace | Written by | Read by |
| --- | --- | --- |
| `hook.<name>` | the upload hook `<name>` only | anyone with `read` |
| `system.labels` | nobody: label changes are reported under it in events, it is never stored | nobody (**404**) |
| other `system.*` | Rustdrive itself only | anyone with `read` |
| anything else | users (and Rustdrive) | anyone with `read` |

Through REST the writer is always a user, so `PUT`, `PATCH` and `DELETE` on `hook.*` and `system.*` answer **403** `forbidden` even for the drive's owner, after the node's access check (a caller who cannot read the node still gets **404**).

## Documents

A document is a JSON object of at most `metadata.max_doc_bytes` (64 KiB by default, [operations](../operations.md#settings)) serialized as compact JSON. An array or a scalar is **400** `invalid_request`; a larger document is **413** `payload_too_large`, and the stored document is left as it was.

The answer to `GET`, `PUT` and `PATCH` is the stored document with its envelope:

```json
{
  "namespace": "legal.contract",
  "doc": {"status": "signed", "party": "Acme"},
  "schemaVersion": 2,
  "etag": "\"4f1c0a...\"",
  "updatedBy": "user-123",
  "updatedAt": "2026-12-04T12:00:00Z"
}
```

`schemaVersion` is the version of the namespace's JSON Schema the document was validated against, absent when the namespace had no schema at its last write. A namespace with a registered schema validates every new document against its latest version and answers **422** `schema_violation` with one `{pointer, message}` per violation ([conventions](conventions.md#errors)); registering a new version never revalidates stored documents, which keep their `schemaVersion` until their next write.

**Merge patch.** `PATCH` applies an RFC 7396 merge patch: members of the patch replace those of the document, objects merge recursively, and `null` removes a member. A missing document is patched as `{}`, so a `PATCH` can create one. The size limit and the schema check apply to the merged document, never to the patch alone: a patch adding one field to a document that already has the required ones is valid, and a patch removing a required field is **422**.

**Metadata belongs to the node.** Uploading a new version, restoring an old one, renaming and moving keep every document unchanged; copying a file or folder copies the documents of every copied node (the copies start a new revision count). Deleting the node for good deletes its documents.

## Concurrency

Each document has an `ETag` (header and `etag` property), derived from the node, the namespace and a revision bumped on every write, so it changes with every write. A new document starts at a revision drawn from a fresh ID, not at 1, so a document deleted and created again never takes back the tags of the deleted one: a client still holding one gets **412**. Metadata writes do not change the node's own `ETag` (`GET /v1/files/{fileId}`): a document's tag covers that document only. `GET /v1/files/{fileId}?fields=metadata` returns every document of the node by namespace, and its `ETag` header folds in their revisions ([search](search.md#expansions)). `PUT`, `PATCH` and `DELETE` honor `If-Match` (strong comparison): a tag that no longer matches answers **412** `precondition_failed` and changes nothing. On a missing document any `If-Match`, even `*`, is **412**. `GET` honors `If-None-Match` (**304**) and `If-Match` (**412**) like every read ([conventions](conventions.md#etags-and-conditional-requests)). Writes to one node's documents are serialized, so two writers reading the same tag cannot both succeed.

## Events

Every `PUT`, `PATCH` and `DELETE` writes a `metadata.updated` event in the same transaction. The change feed ([changes](changes.md)) shows it to readers of the node, with the namespace and the top-level keys whose values changed (added, changed or removed), never the values:

```json
{"kind": "metadata.updated", "fileId": "0190a5e0-...", "fields": {"namespace": "legal.contract", "keys": ["signed_at", "status"]}}
```

A write that changes nothing still records the write, with an empty `keys`. Attaching and detaching labels writes `metadata.updated` with namespace `system.labels`.

## Example

Write a document, patch it with its `ETag`, see a stale `ETag`, a hook namespace and an oversize document refused, read the change feed, and delete the document. `scripts/smoke/metadata.sh` runs exactly this block against a server and checks that it prints the output below; the CI `smoke` job runs it on every pull request.

<!-- smoke:metadata:begin -->
```bash
API=${RUSTDRIVE_URL:-http://127.0.0.1:8080}
AUTH="Authorization: Bearer $RUSTDRIVE_TOKEN"
JSON="Content-Type: application/json"
PATCH="Content-Type: application/merge-patch+json"

# 1. A file in the personal drive, and where the change feed ends now.
root=$(curl -fsS -H "$AUTH" "$API/v1/drives" | jq -r '.drives[] | select(.kind == "personal") | .rootId')
file=$(printf 'contract' | curl -fsS -H "$AUTH" --data-binary @- \
  "$API/v1/files?uploadType=media&parentId=$root&name=contract-$$.txt" | jq -r .id)
cursor=$(curl -fsS -H "$AUTH" "$API/v1/changes/start-cursor" | jq -r .cursor)
doc="$API/v1/files/$file/metadata/legal.contract"

# 2. Write the document, then patch it with the ETag just read.
etag=$(curl -fsS -X PUT -H "$AUTH" -H "$JSON" -d '{"status":"draft","party":"Acme"}' "$doc" | jq -r .etag)
curl -fsS -X PATCH -H "$AUTH" -H "$PATCH" -H "If-Match: $etag" \
  -d '{"status":"signed","signed_at":"2026-12-01"}' "$doc" | jq -cS .doc

# 3. The old ETag is stale now: 412, and nothing changes.
curl -sS -X PATCH -H "$AUTH" -H "$PATCH" -H "If-Match: $etag" -d '{"status":"draft"}' "$doc" | jq -r .code

# 4. A hook's namespace is not the user's (403); a 70 KiB document is too large (413).
curl -sS -o /dev/null -w '%{http_code}\n' -X PUT -H "$AUTH" -H "$JSON" -d '{"iso":100}' \
  "$API/v1/files/$file/metadata/hook.exif"
printf '{"x":"%s"}' "$(head -c 71680 /dev/zero | tr '\0' y)" \
  | curl -sS -o /dev/null -w '%{http_code}\n' -X PUT -H "$AUTH" -H "$JSON" --data-binary @- "$doc"

# 5. The change feed names the changed keys, never their values.
curl -fsS -H "$AUTH" "$API/v1/changes?cursor=$cursor" \
  | jq -cS '.changes[] | select(.kind == "metadata.updated") | .fields'

# 6. Delete the document: 204, then 404.
curl -fsS -o /dev/null -w '%{http_code}\n' -X DELETE -H "$AUTH" "$doc"
curl -sS -o /dev/null -w '%{http_code}\n' -H "$AUTH" "$doc"
```
<!-- smoke:metadata:end -->

It prints:

<!-- smoke:metadata-output:begin -->
```text
{"party":"Acme","signed_at":"2026-12-01","status":"signed"}
precondition_failed
403
413
{"keys":["party","status"],"namespace":"legal.contract"}
{"keys":["signed_at","status"],"namespace":"legal.contract"}
204
404
```
<!-- smoke:metadata-output:end -->
