# Labels

Labels are a tenant-wide catalog of names with a color, attached to files and folders. The code is in `crates/application/src/usecases/labels/` and `crates/interfaces/http/src/routes/{labels,file_labels}.rs`; the spec is `labels` (phase 3). The Rust client (`crates/client`) wraps every route.

| Request | Who | Use |
| --- | --- | --- |
| `GET /v1/labels` | `rustdrive:read`, any member of the tenant | The catalog, by name ignoring case, in pages (`pageSize`, `pageToken`) |
| `POST /v1/labels` | `rustdrive:write`, role admin or member | Create a label: **201** with the label |
| `PATCH /v1/labels/{labelId}` | `rustdrive:admin`, role admin | Rename, recolor or both: **200** with the label |
| `DELETE /v1/labels/{labelId}` | `rustdrive:admin`, role admin | Delete a label and detach it from every node: **204** |
| `PUT /v1/files/{fileId}/labels/{labelId}` | `rustdrive:write`, `write` on the node | Attach a label: **204** |
| `DELETE /v1/files/{fileId}/labels/{labelId}` | `rustdrive:write`, `write` on the node | Detach a label: **204** |

## The catalog

A label has an `id`, a `name` (1 to 64 letters, digits, `-` and `_`), a `color` (`#rrggbb`, stored lowercase), `createdBy` and `createdAt`. Names are unique in the tenant ignoring case: creating `Finance` while `finance` exists, or renaming a label onto another label's name, answers **409** `name_conflict`. The catalog keeps the spelling given. An invalid name or color is **400** `invalid_request`.

Every member lists the catalog, guests included. Admins and members create labels; a guest gets **403** `forbidden`. Renaming, recoloring and deleting change the whole tenant, so they need the admin role and a token with the `rustdrive:admin` scope, like every other tenant-admin operation (decision C13): a token without the scope gets **403** `insufficient_scope`, an admin scope without the admin role **403** `forbidden`. Every refusal writes an audited `authz.denied` event. `PATCH` takes `name` and `color`, both optional; a change to the same values records nothing.

Labels are addressed by ID. An ID that is not a label of the caller's tenant answers **404** `not_found`, whether it never existed, was deleted, or belongs to another tenant; a malformed ID is **400**.

## Labels on files and folders

`PUT` and `DELETE /v1/files/{fileId}/labels/{labelId}` attach and detach a catalog label. They follow the usual access rule ([authz](../authz.md)): without read access to the node the answer is **404**, with read but not `write` it is **403**. Attaching a label the node already carries, or detaching one it does not carry, answers **204** and changes nothing.

Labels belong to the node, not to a version: they stay through new versions, version restores, renames, moves and the trash, and a copy carries the labels of every node it copies. A copy racing a deletion of one of the labels waits for it and leaves that label out; an attach racing it answers **404**.

A node's labels are returned with it only when `fields` names `labels` (`GET /v1/files/{fileId}?fields=id,name,labels`), on a get, a folder listing and a search, read once for the whole page; otherwise a response carries no `labels`. The search term `label:<name>` finds the nodes carrying a label, comparing the name ignoring case ([search](search.md)).

## Events

- Attaching or detaching writes a `metadata.updated` event for the node in the same transaction, with `namespace` `system.labels`, the `label` ID and `change` (`attached` or `detached`). It is in the change feed for everyone who reads the node. `system.labels` is a virtual namespace: it is never stored as a metadata document (once the metadata routes land, task 1.2, `GET /v1/files/{id}/metadata/system.labels` answers 404 and writes 403).
- Deleting a label writes one such `detached` event per node it was on, with `reason` `label_deleted`, in the deletion's transaction: the deletion and its events commit together or not at all. Quarantined and trashed nodes get theirs too; the change feed shows a quarantined node's event once its scan releases it. A label on 10,000 nodes is deleted in about one second against a local PostgreSQL (`crates/adapters/postgres/tests/labels.rs`).
- Catalog changes write `label.created`, `label.updated` (each changed property as `{old, new}`) and `label.deleted` (with the number of nodes it left). They are audited and never in the change feed.

Events carry label IDs, names and colors only.

## Example

A member creates a label and attaches it to a new file, the change feed reports it, an admin recolors the label and then deletes it, which detaches it. `RUSTDRIVE_TOKEN` is a member's token and `RUSTDRIVE_ADMIN_TOKEN` an admin's token of the same organization with the `rustdrive:admin` scope. `scripts/smoke/labels.sh` runs exactly this block against a server and checks that it prints the output below; the CI `smoke` job runs it on every pull request.

<!-- smoke:labels:begin -->
```bash
API=${RUSTDRIVE_URL:-http://127.0.0.1:8080}
AUTH="Authorization: Bearer $RUSTDRIVE_TOKEN"
ADMIN="Authorization: Bearer $RUSTDRIVE_ADMIN_TOKEN"
JSON="Content-Type: application/json"
name="finance-$$"

# 1. A member creates a label; the same name in capitals is taken.
label=$(curl -fsS -H "$AUTH" -H "$JSON" "$API/v1/labels" -d "{\"name\":\"$name\",\"color\":\"#2E7D32\"}")
id=$(echo "$label" | jq -r .id)
echo "$label" | jq -r .color
upper=$(echo "$name" | tr '[:lower:]' '[:upper:]')
curl -sS -H "$AUTH" -H "$JSON" "$API/v1/labels" -d "{\"name\":\"$upper\",\"color\":\"#000000\"}" | jq -r .code

# 2. Attach it to a new file, twice: the second time changes nothing.
root=$(curl -fsS -H "$AUTH" "$API/v1/drives" | jq -r '.drives[] | select(.kind == "personal") | .rootId')
file=$(printf 'Q4 numbers' | curl -fsS -H "$AUTH" --data-binary @- \
  "$API/v1/files?uploadType=media&parentId=$root&name=q4-$$.txt" | jq -r .id)
cursor=$(curl -fsS -H "$AUTH" "$API/v1/changes/start-cursor" | jq -r .cursor)
curl -fsS -X PUT -H "$AUTH" "$API/v1/files/$file/labels/$id"
curl -fsS -X PUT -H "$AUTH" "$API/v1/files/$file/labels/$id"
curl -fsS -H "$AUTH" "$API/v1/changes?cursor=$cursor" \
  | jq -c '.changes[] | {kind, namespace: .fields.namespace, change: .fields.change}'

# 3. A member cannot recolor it (no admin scope); an admin can, then deletes it.
curl -sS -o /dev/null -w '%{http_code}\n' -X PATCH -H "$AUTH" -H "$JSON" "$API/v1/labels/$id" \
  -d '{"color":"#1565C0"}'
curl -fsS -X PATCH -H "$ADMIN" -H "$JSON" "$API/v1/labels/$id" -d '{"color":"#1565C0"}' | jq -r .color
curl -fsS -X DELETE -H "$ADMIN" "$API/v1/labels/$id"

# 4. The label is gone, and the deletion detached it from the file.
curl -sS -o /dev/null -w '%{http_code}\n' -X PUT -H "$AUTH" "$API/v1/files/$file/labels/$id"
curl -fsS -H "$AUTH" "$API/v1/changes?cursor=$cursor" \
  | jq -c '[.changes[] | .fields.change + " " + (.fields.reason // "-")]'
```
<!-- smoke:labels:end -->

It prints:

<!-- smoke:labels-output:begin -->
```text
#2e7d32
name_conflict
{"kind":"metadata.updated","namespace":"system.labels","change":"attached"}
403
#1565c0
404
["attached -","detached label_deleted"]
```
<!-- smoke:labels-output:end -->
