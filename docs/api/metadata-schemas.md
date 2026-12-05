# Metadata schemas

A tenant admin can register a JSON Schema (draft 2020-12) for a metadata namespace. From then on every write to that namespace, on any file or folder of the tenant, is validated against the namespace's latest schema version, and the document records the version it passed. Documents themselves are described in [metadata](metadata.md). The code is in `crates/application/src/usecases/metadata_schemas/`, the validator in `crates/application/src/metadata_schemas/`, the routes in `crates/interfaces/http/src/routes/metadata_schemas.rs`; the spec is `file-metadata` (phase 3). The Rust client (`crates/client`) wraps every route: `register_metadata_schema`, `list_metadata_schemas`, `get_metadata_schema`.

| Request | Who | Use |
| --- | --- | --- |
| `POST /v1/metadata-schemas` | `rustdrive:admin` and the `drive.admin.metadata_schemas` permission (the admin role) | Register the namespace's next schema version |
| `GET /v1/metadata-schemas` | `rustdrive:read`, any member of the tenant | The latest version of every namespace's schema, by namespace, paged (`pageSize`, `pageToken`) |
| `GET /v1/metadata-schemas/{namespace}` | `rustdrive:read`, any member of the tenant | The latest version, or `?version=N` |

Schemas are tenant-wide: every member reads them (the web app builds its metadata forms from them), and another tenant's schemas are never visible. A caller without the admin scope gets **403** `insufficient_scope`; with the scope but without the permission, **403** `forbidden`, recorded as an `authz.denied` event.

## Registering a schema

`POST /v1/metadata-schemas` takes `namespace` (two lowercase segments, such as `legal.contract`; see [metadata](metadata.md)) and `schema`. The answer is **201** with `namespace`, `version`, `schema`, `createdBy` and `createdAt`. The first registration of a namespace is version 1; registering again creates the next version. Versions are never changed or deleted. Registering writes an audited `metadata_schema.registered` event naming the namespace and the version (never the schema); it is not in the change feed.

A schema is refused when:

| Answer | When |
| --- | --- |
| **400** `invalid_request` | The namespace is not two lowercase segments, or it is a `system.*` namespace (see below) |
| **413** `payload_too_large` | The schema is over 64 KiB, serialized as compact JSON |
| **422** `schema_violation` | The schema is not a valid draft 2020-12 schema, declares another `$schema` dialect, or has a `$ref`, `$dynamicRef` or `$recursiveRef` that does not start with `#` |

A 422 lists each problem in `violations`, as `{pointer, message}` with the JSON Pointer into the schema (`/properties/status/type`).

**References stay inside the schema.** `#/$defs/party` works; `https://...`, `file:...` and relative URIs such as `other.json` are refused at registration, and the server is built without the ability to fetch a schema, so no schema can make it reach a URL.

**Validation semantics.** `format` is asserted, not just annotated: `"format": "date"` requires an RFC 3339 full date. `pattern` and `patternProperties` use a linear-time regular expression engine, so look-around and backreferences are refused (422) and no pattern can make validation slow.

**Reserved namespaces.** `system.*` namespaces take no schema: `system.labels` holds no documents, and the others are written by Rustdrive alone, so a tenant admin cannot make Rustdrive's own writes fail. `hook.*` namespaces do take schemas, and an upload hook's write is validated like a user's: one that breaks the schema fails with 422 like any other write.

The reference and dialect checks apply to every subschema, wherever it sits (`properties`, `$defs`, `items`, ...). A `$ref` inside `const`, `enum`, `default` or `examples` is data, not a reference, but a property *named* `default` is a subschema like any other.

## How writes are validated

Every `PUT` and `PATCH` of `/v1/files/{fileId}/metadata/{namespace}` validates the document against the namespace's latest schema version, inside the writing transaction. For a `PATCH` it is the merged document that is validated, never the patch.

- A namespace without a schema accepts any JSON object; the document has no `schemaVersion`.
- A valid document is stored with `schemaVersion` set to the version it passed.
- An invalid one answers **422** `schema_violation` and nothing changes. `violations` holds at most 100 entries, each the JSON Pointer into the document (`/status`; empty for the document itself, as for a missing required member) and a message. Messages do not repeat the offending values.

Registering a new version never touches stored documents: a document written under version 1 reports `schemaVersion: 1` until it is next written, and that write is validated against the newest version.

Compiled schemas are cached per process by `(tenant, namespace, version)`. A version never changes, so the cache never serves a stale schema, and a new version takes effect on the next write on every node.

## Example

Register a contract schema, see a member and a remote reference refused, register a second version, and read both. The namespace is new on every run, so the versions printed are always 1 and 2. `RUSTDRIVE_ADMIN_TOKEN` is a token of a tenant admin with the `rustdrive:admin` scope, `RUSTDRIVE_TOKEN` one of a member of the same tenant without it. `scripts/smoke/metadata-schemas.sh` runs exactly this block against a server and checks that it prints the output below; the CI `smoke` job runs it on every pull request.

<!-- smoke:schemas:begin -->
```bash
API=${RUSTDRIVE_URL:-http://127.0.0.1:8080}
ADMIN="Authorization: Bearer $RUSTDRIVE_ADMIN_TOKEN"
AUTH="Authorization: Bearer $RUSTDRIVE_TOKEN"
JSON="Content-Type: application/json"
NS="legal.contract_$$"

# 1. The contract schema, registered by the admin: version 1.
cat > contract.schema.json <<'EOF'
{
  "type": "object",
  "required": ["status"],
  "additionalProperties": false,
  "$defs": {"name": {"type": "string", "minLength": 1}},
  "properties": {
    "status": {"enum": ["draft", "signed"]},
    "party": {"$ref": "#/$defs/name"},
    "value": {"type": "number", "minimum": 0},
    "signed_at": {"type": "string", "format": "date"}
  }
}
EOF
# body FILE: the request registering the schema in FILE for $NS.
body() { jq -n --arg ns "$NS" --slurpfile schema "$1" '{namespace: $ns, schema: $schema[0]}'; }
body contract.schema.json | curl -fsS -H "$ADMIN" -H "$JSON" --data-binary @- \
  "$API/v1/metadata-schemas" | jq -c '{version}'

# 2. A member cannot register one; nor can anyone register a remote reference.
body contract.schema.json | curl -sS -H "$AUTH" -H "$JSON" --data-binary @- \
  "$API/v1/metadata-schemas" | jq -r .code
echo '{"$ref": "https://example.com/contract.json"}' > remote.json
body remote.json | curl -sS -H "$ADMIN" -H "$JSON" --data-binary @- \
  "$API/v1/metadata-schemas" | jq -c '{code, pointers: [.violations[].pointer]}'

# 3. Version 2 also allows "archived".
jq '.properties.status.enum += ["archived"]' contract.schema.json > v2.json
body v2.json | curl -fsS -H "$ADMIN" -H "$JSON" --data-binary @- \
  "$API/v1/metadata-schemas" | jq -c '{version}'

# 4. Any member reads the latest version, or an older one by number.
curl -fsS -H "$AUTH" "$API/v1/metadata-schemas/$NS" \
  | jq -c '{version, status: .schema.properties.status.enum}'
curl -fsS -H "$AUTH" "$API/v1/metadata-schemas/$NS?version=1" \
  | jq -c '{version, status: .schema.properties.status.enum}'
```
<!-- smoke:schemas:end -->

It prints:

<!-- smoke:schemas-output:begin -->
```text
{"version":1}
insufficient_scope
{"code":"schema_violation","pointers":["/$ref"]}
{"version":2}
{"version":2,"status":["draft","signed","archived"]}
{"version":1,"status":["draft","signed"]}
```
<!-- smoke:schemas-output:end -->

Continuing in the same shell, write a contract document on a new folder: it passes version 2 and records it, and an unknown `status` is refused naming `/status`. A test (`crates/application/tests/metadata_schemas_doc.rs`) checks that this document validates against the schema above.

<!-- smoke:schemas-writes:begin -->
```bash
cat > contract.json <<'EOF'
{"status": "signed", "party": "Acme", "value": 12000, "signed_at": "2026-12-01"}
EOF
root=$(curl -fsS -H "$AUTH" "$API/v1/drives" | jq -r '.drives[] | select(.kind == "personal") | .rootId')
folder=$(curl -fsS -H "$AUTH" -H "$JSON" "$API/v1/files" \
  -d "{\"kind\":\"folder\",\"name\":\"Contracts $$\",\"parentId\":\"$root\"}" | jq -r .id)
curl -fsS -X PUT -H "$AUTH" -H "$JSON" --data-binary @contract.json \
  "$API/v1/files/$folder/metadata/$NS" | jq -c '{schemaVersion}'
echo '{"status": "maybe"}' | curl -sS -X PUT -H "$AUTH" -H "$JSON" --data-binary @- \
  "$API/v1/files/$folder/metadata/$NS" | jq -c '{code, pointers: [.violations[].pointer]}'
```
<!-- smoke:schemas-writes:end -->

It prints:

<!-- smoke:schemas-writes-output:begin -->
```text
{"schemaVersion":2}
{"code":"schema_violation","pointers":["/status"]}
```
<!-- smoke:schemas-writes-output:end -->

## Errors

| Answer | When |
| --- | --- |
| **400** `invalid_request` | A malformed namespace; a `system.*` namespace at registration |
| **403** `insufficient_scope` / `forbidden` | Registering without the admin scope / without `drive.admin.metadata_schemas` |
| **404** `not_found` | `GET` of a namespace without a schema, or of a version it does not have |
| **409** `conflict` | Two registrations of the same namespace raced for one version; retry |
| **413** `payload_too_large` | A schema over 64 KiB |
| **422** `schema_violation` | An invalid schema at registration (pointers into the schema), or a document that breaks the latest schema (pointers into the document) |
