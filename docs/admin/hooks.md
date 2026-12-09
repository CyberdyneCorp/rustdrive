# Administering upload hooks

Upload hooks are tenant WebAssembly components that run when a file is uploaded. A **pre-commit** hook runs before the new file or version becomes visible and may reject it; a **post-commit** hook runs afterwards as a background job and may add metadata in its own `hook.<name>` namespace, labels and annotations. This page is for the tenant admins who install hooks. How to write one (the `rustdrive:hooks` WIT world, the limits) is in [docs/hooks.md](../hooks.md); the deployment side (the `hooks` role, `hooks.*` settings) is in [docs/operations.md](../operations.md). The spec is `upload-hooks` (phase 5, decisions C7, C12, C13 and C19 of `openspec/changes/archive/2026-12-09-phase-5-events-hooks`).

The code:

- `crates/application/src/usecases/hooks/{components,bindings,runs,test_run,retention}.rs`: the use cases.
- `crates/adapters/postgres/src/{hook_components,hook_bindings,hook_runs}.rs`: the tables (migration 0801).
- `crates/interfaces/http/src/routes/{hooks,hook_bindings}.rs`: the REST routes.

## Who may administer hooks

Every request below needs a token with the `rustdrive:admin` scope **and** the `drive.admin.hooks` permission. Tenant admins hold the permission; members do not, unless an organization grants it through its permissions. A token without the scope gets 403 `insufficient_scope`; one without the permission gets 403 `forbidden`, and the refusal is recorded in the audit log as `authz.denied`. Hooks run with no user's access, so installing one is an admin decision.

| Request | Use |
| --- | --- |
| `POST /v1/hooks?name=<name>` | Upload the next version of component `<name>` (body: the component, `application/wasm`). **201** with the version |
| `GET /v1/hooks` | The tenant's component versions, by name then version, in pages (`pageSize`, `pageToken`) |
| `GET /v1/hooks/{id}` | One component version |
| `POST /v1/hooks/{id}/test?name=<file>&mimeType=<type>` | Dry run on a sample file (the body). **200** with what the runs decided |
| `GET /v1/hooks/{id}/runs` | The version's runs, newest first, in pages |
| `GET /v1/hook-bindings` | The bindings, by trigger (pre-commit first), priority, then ID, in pages |
| `POST /v1/hook-bindings` | Bind a component version to a trigger. **201** |
| `PATCH /v1/hook-bindings/{id}` | Enable, disable, refilter, reorder or rebind. Only the fields sent change |
| `DELETE /v1/hook-bindings/{id}` | Remove a binding; the component version stays. **204** |

An unknown component or binding is 404, as is one of another tenant.

## Uploading a component

```sh
curl -X POST "$API/v1/hooks?name=reject_executables" \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/wasm' \
  --data-binary @reject_executables.wasm
```

```json
{"id": "0190…", "name": "reject_executables", "version": 1, "sha256": "9f2c…",
 "witVersion": "0.1.0", "size": 48213, "state": "staged", "createdBy": "root",
 "createdAt": "2026-12-06T10:00:00Z"}
```

- The **name** is a lowercase letter followed by lowercase letters, digits or `_` (at most 123 characters; `exif-extractor` is refused, `exif_extractor` is fine). It is also the component's metadata namespace: a hook named `exif_extractor` writes only `hook.exif_extractor`.
- Each upload under a name is its **next version** (1, 2, 3, …). Versions are never changed or deleted, so every earlier version stays available to roll back to.
- The bytes are **validated before anything is stored**: the hooks role checks that the component implements a supported version of the `rustdrive:hooks` `upload-hook` world (exports `pre-commit` and `post-commit`, no `wasi:sockets` or `wasi:http` imports). A component that does not is 422 `invalid_component`, with the reason in `mismatch`:

  ```json
  {"code": "invalid_component", "status": 422,
   "mismatch": "world `upload-hook` lacks export `post-commit`", …}
  ```

- Without a reachable hooks role (`hooks.endpoint` unset or the role down) the upload is 503 `unavailable`: the API nodes never parse untrusted WebAssembly themselves.
- A component is at most `hooks.max_component_bytes` (16 MiB by default); a larger one is 413.
- `state` is `staged` until a binding names the version, then `bound`. A new version is never bound by itself.

## Testing before binding

Test a version on a sample before any upload depends on it:

```sh
curl -X POST "$API/v1/hooks/$ID/test?name=setup.exe&mimeType=application/x-msdownload" \
  -H "Authorization: Bearer $TOKEN" --data-binary @setup.exe
```

```json
{"preCommit": {"outcome": "rejected", "reason": "executables are not allowed",
               "labels": [], "annotations": [], "logs": [], "fuel": 81233, "durationMs": 3}}
```

The test runs the component's `pre-commit` export on the sample with the pre-commit limits and, only when it accepted, its `post-commit` export with the post-commit limits (`postCommit` in the answer). Each result shows the outcome, the reason a rejection gives the uploader (control characters removed, at most 1 KiB), the metadata, labels and annotations the hook would write, its log lines, the fuel burnt, the duration, and for a failed run the error.

A test commits nothing: no file, version, metadata, label or event. It writes one run record per run with trigger `test` and no binding or file, so tests show up in the version's run history. The sample is at most `upload.simple_max_bytes`; the hook sees it as a file at `/<name>`, with no stored metadata. Without a hooks role the test is 503 and records nothing.

## Binding

A binding attaches one component version to a trigger:

```sh
curl -X POST "$API/v1/hook-bindings" -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' -d '{
    "componentId": "'$ID'", "trigger": "pre_commit",
    "filter": {"folderId": "'$FOLDER'", "mimeTypes": ["application/*"], "maxSize": 104857600},
    "priority": 10, "enabled": true, "failOpen": false}'
```

| Field | Meaning |
| --- | --- |
| `componentId` | The component version to run |
| `trigger` | `pre_commit` (before the commit, may reject) or `post_commit` (a job after the commit) |
| `filter.folderId` | Only uploads into this folder's subtree. It must be a folder you can read (404 otherwise); deleting the folder deletes the binding |
| `filter.mimeTypes` | Only these MIME types, exact (`application/pdf`) or by type (`image/*`); at most 50 |
| `filter.minSize`, `filter.maxSize` | Inclusive bounds on the upload's size in bytes |
| `priority` | Lower runs first; ties by binding ID. Default 0 |
| `enabled` | Whether the binding runs. **Default `false`**: create, check, then enable |
| `failOpen` | Pre-commit only: a run that fails (trap, timeout, limit, crash, no hooks role) accepts the upload instead of rejecting it. Default `false` |

Absent filter fields do not restrict. For each upload, the enabled pre-commit bindings whose filter matches run in priority order; the first rejection wins and the uploader gets 422 `hook_rejected` with its reason. A run that fails rejects the upload with the generic reason "the upload was rejected by an upload hook", unless its binding fails open. Fail closed is the default on purpose: a broken scanner should stop uploads, not wave them through. Use `failOpen` only for hooks that annotate rather than guard.

## Enabling, disabling and rolling back

`PATCH /v1/hook-bindings/{id}` changes only the fields sent:

```sh
# Enable
curl -X PATCH "$API/v1/hook-bindings/$BINDING" -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' -d '{"enabled": true}'
# Roll back to version 2 of the same component
curl -X PATCH "$API/v1/hook-bindings/$BINDING" -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' -d '{"componentId": "'$V2'"}'
```

**Rebinding is the rollback path.** When version 3 of a hook misbehaves, point its binding back at version 2: uploads after the change run version 2. A binding can only be rebound to another version of the **same name**; another name is 422 `invalid_component` (a different hook is a different binding). A request that changes nothing writes nothing.

To stop a hook at once, disable its binding (`{"enabled": false}`) or delete it. Disabling keeps the binding's filter and priority for later.

## Run history

```sh
curl "$API/v1/hooks/$ID/runs" -H "Authorization: Bearer $TOKEN"
```

Each run shows its trigger (`pre_commit`, `post_commit` or `test`), the binding and the file and version it ran for (absent for tests, and the file for a rejected new file, which never existed), the outcome, the reason, fuel, duration and, for failures, the error. Outcomes:

| Outcome | Meaning |
| --- | --- |
| `accepted` | Pre-commit: the hook accepted the upload |
| `rejected` | Pre-commit: the hook rejected it, with a reason |
| `completed` | Post-commit: the hook finished; its writes were applied |
| `failed` | The component returned an error |
| `trapped` | The component trapped |
| `timeout` | The run passed its budget (`hooks.pre_commit_budget_ms`, `hooks.post_commit_budget_ms`) |
| `limit_exceeded` | Fuel or memory ran out |
| `crashed` | The hooks role lost the run |

The `error` field is for admins only; uploaders only ever see a rejection's reason or the generic one. Run records are kept `hooks.run_retention_days` (30 by default) and then deleted by the `hooks.run_retention` singleton, which runs hourly on the worker role across every tenant. Deleting a binding keeps its runs (without the binding).

## Audit

Every lifecycle change writes an audited event, so the audit log (`GET /v1/admin/audit`) records who did what. None of these events reach the change feed.

| Event | When | Payload |
| --- | --- | --- |
| `hook.uploaded` | A component version is stored | `component`, `name`, `version`, `sha256`, `size` |
| `hook_binding.created` | A binding is created | `binding`, `component`, `name`, `version`, `trigger`, `enabled`, `failOpen`, `priority`, `filter` |
| `hook_binding.updated` | A binding changes: enabling, disabling and rebinding each write one | `binding`, `component`, `name`, `version` (as bound after the change), `trigger`, `enabled`, `changes` |
| `hook_binding.deleted` | A binding is deleted | `binding`, `component`, `name`, `version`, `trigger` |

`changes` holds each changed field (`enabled`, `componentId`, `filter`, `priority`, `failOpen`) as `{"old": …, "new": …}`. The event's actor is the admin. Hook runs themselves are not audited; they are in the run history, and an upload's `hook.completed` and `hook.failed` events are in the change feed of those who can read the file.

## A safe rollout

1. Upload the new version (`POST /v1/hooks?name=…`); it is staged.
2. Test it on samples that it should accept and reject (`POST /v1/hooks/{id}/test`).
3. For a new hook, create the binding disabled, narrowed by folder and MIME type, then enable it. For a new version of a bound hook, rebind (`PATCH … {"componentId": …}`).
4. Watch `GET /v1/hooks/{id}/runs` for `failed`, `timeout` or `limit_exceeded`.
5. If uploads are rejected wrongly, rebind to the previous version or disable the binding.
