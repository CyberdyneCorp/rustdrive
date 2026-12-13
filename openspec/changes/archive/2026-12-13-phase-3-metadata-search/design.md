# Design: Phase 3 — Metadata & search

## Context

Phases 1–2 give Rustdrive a tree, versions, encryption, an event stream (D9) and ReBAC through `AuthzPort` (D5). Every read path already filters by `read` permission. Phase 3 adds structured data about nodes. PostgreSQL is the source of truth for it (D2), and it never reaches RustFS. The table shapes are in [docs/architecture.md](../../../docs/architecture.md#data-model-postgresql).

## Goals / Non-Goals

**Goals:**
- One metadata store that users, hooks (phase 5), S3 tags and WebDAV properties (phase 4a) and MCP (phase 4b) all write through, with namespace ownership enforced in one place.
- A filter language that compiles to indexed SQL with bound parameters only.
- Search that stays correct under ReBAC without leaking counts.

**Non-Goals:**
- Content indexing, OCR and semantic search (backlog). The `search` port is shaped so a pgvector or external index can be added later.
- Per-version metadata. Metadata is per node by decision; annotations carry the version link instead.

## Decisions

### D-3.1 Ports and adapters (D1)

| Port (`application`) | Adapter | Notes |
| --- | --- | --- |
| `MetadataRepo` | `adapters/postgres` | `metadata`, `metadata_schemas`; ETag = hash of `(node_id, namespace, updated_at, doc)` |
| `SchemaValidator` | `application` (jsonschema crate, draft 2020-12) | Compiled schemas cached per `(tenant, namespace, version)` |
| `AnnotationRepo`, `CommentRepo`, `LabelRepo` | `adapters/postgres` | `annotations`, `comments`, `labels`, `node_labels` |
| `SearchIndex` | `adapters/postgres` | Compiles a `FilterAst` to SQL over a `SearchScope`; later adapters (pgvector, external) implement the same port |
| `AuthzPort` | phase-2 `RebacAuthz` over `RebacPort` (Pyloros, behind `CachedRebac`) | `readable_nodes` (`check_bulk`, ≤ 100 per call) on search candidates; new `readers_among` for mentions (D-3.7 C7) |

Use cases enforce namespace ownership: the caller kind (`User`, `Hook(name)`, `System`) decides which namespaces it may write. The REST, MCP, S3 and WebDAV interfaces only pass the caller kind; none decides itself. The caller kind is a use-case argument (`MetadataWriter`), not a `RequestContext` field (D-3.7 C3).

### D-3.2 Metadata storage and indexing

- `metadata(tenant_id, node_id, namespace, doc JSONB, schema_version, revision, updated_by, updated_at)`, with primary key `(tenant_id, node_id, namespace)`. A schema version is identified by `(tenant_id, namespace, version)`, so the document stores only `schema_version` under a composite foreign key to `metadata_schemas`; there is no `schema_id` (D-3.7 C16). The ETag is derived from `(node_id, namespace, revision)`; `revision` is bumped on every write, so the ETag never depends on timestamp precision (D-3.7 C5).
- A GIN index with `jsonb_path_ops` on `doc`, and a btree on `(namespace, node_id)`.
- Equality terms compile to `doc @> $1`, which uses the GIN index. Range terms compile to `(doc #>> $path)::numeric > $2` for a number literal and to a byte-order string comparison (`COLLATE "C"`) for a string literal, guarded by a `jsonb_typeof` check so a type mismatch is no match rather than an error. There is no timestamptz cast: ISO 8601 dates written in one form order chronologically as strings (D-3.7 C16).
- Labels are stored in `node_labels`, not in `metadata`. For events they are exposed as the virtual namespace `system.labels`, so consumers have one event kind to follow.
- Copy duplicates `metadata` and `node_labels` rows in the copy transaction. Version upload and restore never touch them.

### D-3.3 Filter language

Hand-written recursive-descent parser in `domain` (no I/O), producing a `FilterAst` with spans for error offsets. Limits are 2,000 characters and 20 terms. Key paths are validated against `[a-z0-9_]+(\.[a-z0-9_]+)*`. Compilation in the Postgres adapter emits SQL with numbered placeholders only; key paths become `text[]` parameters for `#>>`, never string fragments. A property test round-trips random ASTs through print → parse, and a fuzz target runs the parser on arbitrary input.

### D-3.4 Authz-filtered search (D5)

1. Build the caller's `SearchScope` before any candidate is read: the drives the caller reads (`AuthzPort::readable_drives`) plus the share roots, the `share_index` rows of the caller, their groups and their organization (at most 10,000, as for shared-with-me), minus roots inside a readable drive. The ReBAC model has no exclusion (read flows from drive to every descendant, and from a granted node to its subtree), so every node in the scope is readable unless a grant changed since the rows were read.
2. Run the compiled SQL scoped by `tenant_id` and the scope (`drive_id = ANY($drives) OR path <@ ANY($roots)`), excluding trashed (unless the query names `trashed`) and quarantined nodes and every drive's root folder (it stands for the drive, which search does not return; D-3.7 C16), ordered by `orderBy` then `id`, fetching batches of 200 candidates after the cursor.
3. Confirm each batch with `AuthzPort::readable_nodes` (one `read` item per node, `check_bulk` chunks of 100), so a revocation the scope has not seen yet still hides the node.
4. Fill the page (default 50, at most 100) with readable results and encode the last examined candidate in the signed page token.
5. Stop after 5 batches with a partial page and a token, so a query cannot scan without bound in one request.

No total count is returned, so unreadable matches are never revealed. The perf test follows the phase-2 listing perf test: in CI an instant graph answers the checks, so the run measures Rustdrive's share; with the Pyloros test variables set it runs against a co-located Pyloros (D-3.7 C11).

### D-3.5 Annotations and comments

- Annotation anchors are validated by a domain enum `Anchor { TextRange, BBox, TimeRange }` with serde tagging matching the architecture doc's JSON. `version_id` is set from the node's current version at creation. `on_current_version` is computed on read.
- Comments follow the architecture doc's `comments(id, node_id, thread_id, parent_id, …)`. A reply to a reply is normalized to the root before insert. Mentions are parsed from the body (at most 20 distinct users). Each mentioned user must be a member of the tenant and hold `read` on the file; a bulk check is for one user only, so this is one `check` per mentioned user, run concurrently through `AuthzPort::readers_among`. The request fails with 422 before any write.
- Bodies are stored as given. Sanitizing is the client's job: the web app renders Markdown without raw HTML. Events never carry bodies.

### D-3.6 Web (D11)

- New view models: `PreviewVM` (type routing), `MetadataPanelVM`, `SchemaFormVM` (JSON Schema → field descriptors; the generated form covers string, number, integer, boolean, enum, date, array of primitives, and nested objects to depth 2, with a JSON fallback beyond), `AnnotationLayerVM`, `CommentsVM` and `SearchVM` (with an AST-level suggestion helper shared with the parser's token list exported in the OpenAPI extension `x-filter-fields`).
- PDF rendering uses pdf.js in a worker. Markdown uses a renderer with raw HTML disabled. Images, audio and video use object URLs from the streamed download. Previews never execute file content in the app origin; HTML files are not previewed.

### D-3.7 Decisions taken before wave 1 (C1–C16) and later (C17)

Phase 2 shipped code that D-3.1 to D-3.6 did not assume: `AuthzPort` answered by `RebacAuthz` over `RebacPort`, bulk checks for one user at a time, the `share_index` projection, quarantine (B9), the 501 placeholder defaults of new `Tx` accessors, and signed page tokens with a `fields` projection. These decisions, recorded in [streams.md](streams.md) section 0, settle the differences; every stream treats them as fixed. Where this table refines D-3.1 to D-3.6, this table wins. C16 records the contract details wave 1 settled while writing the schema, ports and route stubs; C17 one wave 3 settled for the web annotation layer.

| # | Decision |
| --- | --- |
| C1 | Migrations 0500–0549 create every phase-3 table (`metadata`, `metadata_schemas`, `labels`, `node_labels`, `annotations`, `comments`, `comment_mentions`) and the `pg_trgm` extension. Every table carries `tenant_id` and references `nodes (tenant_id, id)` with `ON DELETE CASCADE`, so purge needs no new code. `annotations.version_id` has no foreign key: an annotation outlives a deleted version and reads `on_current_version: false`. Later streams add indexes in reserved ranges (0550–0649) |
| C2 | New transactional repositories are `Tx` accessors (`metadata`, `metadata_schemas`, `labels`, `annotations`, `comments`) with 501 placeholder defaults, as in phase 2, until each owning stream overrides them on `PgTx`. `SearchIndex` and `SchemaValidator` are `Services` ports (not transactional). Phase-2 task 8.6 removes only the phase-2 defaults; phase-3 task 8.6 removes the rest, with the placeholder module: the five accessors are required `Tx` methods |
| C3 | The caller kind is a domain enum `MetadataWriter { User, Hook(HookName), System }` passed to the metadata use cases as an argument, not a `RequestContext` field. HTTP passes `User`. The namespace write rule (`hook.<name>` only by `Hook(name)`, `system.*` only by `System`) is a pure domain function |
| C4 | A namespace is exactly two segments (`legal.contract`), so in `metadata.<a>.<b>.<key path>` the first two segments are the namespace. `system.labels` is virtual: never stored, absent from `fields=metadata`, `GET` on it answers 404 and writes 403 |
| C5 | Metadata ETags derive from a per-document `revision` bumped on every write, not from `updated_at` (timestamp precision bit phase 2). Copy duplicates `metadata` and `node_labels` rows per copied node: W1 adds the two calls (`tx.metadata().copy_node`, `tx.labels().copy_node`) in `usecases/tree/copy.rs`; the owning streams implement them |
| C6 | New event kinds, all `Readers` in the change feed: `metadata.updated`, `annotation.created|updated|resolved|reopened|deleted`, `comment.created|updated|deleted|resolved|reopened`. `annotation.deleted` and `comment.deleted` are always audited; the others are audited like `file.updated`. Hidden and audited: `metadata_schema.registered`, `label.created|updated|deleted`. Deleting a label detaches it and writes one `metadata.updated` (`system.labels`) per affected node in the same transaction |
| C7 | Mentions are `@` followed by `[A-Za-z0-9._:-]{1,255}`, at most 20 distinct users per comment. Each must be a tenant member (`MemberDirectory`) and a reader: `AuthzPort` gains `readers_among(ctx, node, users) -> Vec<bool>`, answered by `RebacAuthz` with one `check` per user, run concurrently through the decision cache (a `BulkCheck` is for one user only). Annotations and comments attach to files only; a folder or shortcut answers 400 `invalid_request` |
| C8 | Search is scoped before it is checked (D-3.4): a `SearchScope { drives, roots }` from `readable_drives` and the `share_index` rows of the caller, their groups and their organization. W1 moves the subject-list helper out of `usecases/sharing/shared_with_me.rs` into `usecases/subjects.rs` so search and shared-with-me share it |
| C9 | Search is `GET /v1/files?q=`. `parentId` becomes optional: exactly one of `parentId` and `q` (400 `invalid_request` otherwise; filter by folder with the `parent` term). With `q`, the `trashed` and `foldersFirst` parameters answer 400 (use the `trashed` term). `orderBy` gains `createdTime`; search defaults to `modifiedTime` descending, `pageSize` 50, at most 100. The page token binds `q`, `orderBy` and `descending`. The `owner` term matches the node's creator (`created_by`) |
| C10 | `metadata` and `labels` are expansions: returned only when named in `fields` (not when `fields` is absent or `*`). `labels` works on get, listing and search with one batched read per page; `metadata` on `GET /v1/files/{id}` only |
| C11 | The search perf test is `crates/bin/rustdrive/tests/search_perf.rs`, built like the phase-2 listing perf test: a 1,000,000-node tenant seeded with set-based SQL, an instant graph in CI, a co-located Pyloros when its test variables are set. The parser fuzz target is a `cargo fuzz` crate under `fuzz/` (outside the workspace members), run 10 minutes by `.github/workflows/fuzz.yml` on pull requests touching the parser and nightly |
| C12 | New error codes: `invalid_query` (400, problem field `offset`), `schema_violation` (422, `violations` of `{pointer, message}`), `invalid_anchor` (422), `invalid_mention` (422, `users`). A duplicate label is `name_conflict` (409); an oversize document `payload_too_large` (413); a stale `If-Match` `precondition_failed` (412) |
| C13 | Schema registration needs the new product permission `drive.admin.metadata_schemas`, in the admin role's static table. The label catalog follows the labels spec by role: admin and member create, admin renames, recolors and deletes. Renaming, recoloring and deleting change the whole tenant, so their routes need the `rustdrive:admin` scope like every other tenant-admin operation; creating needs `rustdrive:write` |
| C14 | Web: W1 adds the preview dependencies (`pdfjs-dist`, a Markdown renderer with raw HTML disabled), the CSP additions they need (`worker-src 'self'`, `blob:` for `img-src` and `media-src`, nothing for `script-src`), the model interfaces, types and fakes of every phase-3 area, and their wiring in `di.ts`. Later web streams fill the HTTP mapping of their own area only |
| C15 | Quarantine (B9) and A15 apply unchanged: metadata, labels, annotations and comments of a quarantined or unreadable node answer 404 through `TreeRepo` and `AuthzPort`; `SearchIndex` reads `nodes` itself, so its SQL excludes `quarantined` nodes explicitly |
| C16 | Settled in wave 1. (a) `metadata` stores `schema_version` only, under the composite foreign key `(tenant_id, namespace, schema_version)`; there is no `schema_id`. (b) Metadata range terms compare numbers numerically and strings in byte order (`COLLATE "C"`), never through a timestamptz cast. (c) `SearchIndex` never returns a drive's root folder. (d) Labels are attached and detached by catalog ID: `PUT` and `DELETE /v1/files/{id}/labels/{labelId}`; an unknown ID is 404, a malformed one 400. (e) Annotations and threads are resolved and reopened with `PATCH {"resolved": true or false}` on the annotation or the thread's root comment, writing `annotation.resolved` or `annotation.reopened` (`comment.resolved` or `comment.reopened`). `GET /v1/files/{id}/comments` answers a `CommentThreadList`: each thread's root with its replies, oldest reply first. (f) Comment replies and mentions reference their comment by `(tenant_id, node_id, id)`, so they stay on its file, and a reply names the root as its parent. The thread keys are `NO ACTION`: a root that gains a reply while it is being deleted makes the delete fail (409 `conflict`) instead of taking the reply with it; deleting the file still removes every thread. Counting a root's replies locks the root, so a reply racing the root's deletion is either counted (the root stays as a tombstone for it) or waits and fails with 409 `conflict`. (g) An annotation body is a JSON object of at most 32 KiB (400, 413). (h) A registered schema is at most 64 KiB (413) and never resolves a remote `$ref` (422); `jsonschema` is built without its retrieval features. (i) A filter AST nests at most 32 levels of `AND`, `OR` and `NOT`. (j) `metadata.max_doc_bytes` (1 to 65,536), `search.batch_size` (1 to 1,000), `search.max_batches` (1 to 20) and `search.max_share_roots` (1 to 10,000) outside their range stop startup |
| C17 | A `text_range` anchor counts Unicode code points (Unicode scalar values in Rust, `len` of a Python `str`), not UTF-16 units or bytes: an emoji is one character. The web maps DOM offsets, which count UTF-16 units, to code points both ways. For a Markdown file the web layer counts the rendered text it shows, not the source |

## Risks / Trade-offs

| Risk | Mitigation |
| --- | --- |
| Search scans many unreadable candidates for users with narrow access | Candidates come only from the caller's readable drives and share roots (C8), batch cap of 5 per request with a continuation token, perf test with a narrow-access user profile |
| Token theft from the browser (XSS), register item for phase 1, widened by previews | Raw HTML disabled in Markdown, pdf.js in a worker, no HTML preview, strict CSP kept; a Playwright test asserts that a script inside Markdown does not execute |
| JSONB range queries bypass the GIN index | Equality-first compilation; the perf test includes range terms; expression indexes can be added per hot namespace without spec change |
| Schema evolution breaks existing documents | Documents keep the schema version they were validated against; only new writes use the latest version |
| Filter language injection | Bound parameters only, key-path allowlist regex, fuzz target in CI |
| Hook namespaces written by users | Namespace ownership enforced in the use case by caller kind, with a test per interface once phases 4a, 4b and 5 add callers |
