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
| `SearchIndex` | `adapters/postgres` | Compiles a `FilterAst` to SQL; later adapters (pgvector, external) implement the same port |
| `AuthzPort` | existing Pyloros adapter | `check_bulk` on search candidates |

Use cases enforce namespace ownership: the caller kind (`User`, `Hook(name)`, `System`) decides which namespaces it may write. The REST, MCP, S3 and WebDAV interfaces only pass the caller kind; none decides itself.

### D-3.2 Metadata storage and indexing

- `metadata(node_id, namespace, doc JSONB, schema_id, schema_version, etag, updated_by, updated_at)`, with primary key `(node_id, namespace)`.
- A GIN index with `jsonb_path_ops` on `doc`, and a btree on `(namespace, node_id)`.
- Equality terms compile to `doc @> $1`, which uses the GIN index. Range terms compile to `(doc #>> $path)::numeric > $2`, or to a timestamptz cast, guarded by a `jsonb_typeof` check so a type mismatch is no match rather than an error.
- Labels are stored in `node_labels`, not in `metadata`. For events they are exposed as the virtual namespace `system.labels`, so consumers have one event kind to follow.
- Copy duplicates `metadata` and `node_labels` rows in the copy transaction. Version upload and restore never touch them.

### D-3.3 Filter language

Hand-written recursive-descent parser in `domain` (no I/O), producing a `FilterAst` with spans for error offsets. Limits are 2,000 characters and 20 terms. Key paths are validated against `[a-z0-9_]+(\.[a-z0-9_]+)*`. Compilation in the Postgres adapter emits SQL with numbered placeholders only; key paths become `text[]` parameters for `#>>`, never string fragments. A property test round-trips random ASTs through print → parse, and a fuzz target runs the parser on arbitrary input.

### D-3.4 Authz-filtered search (D5)

1. Run the compiled SQL scoped by `tenant_id`, excluding trashed nodes, ordered by `orderBy`, fetching batches of 200 candidates after the cursor.
2. Short-circuit candidates whose ancestor folder is readable. One `check` per distinct parent is cached for the request.
3. Run `check_bulk` on the rest, in chunks of 100.
4. Fill the page of 50 readable results and encode the last examined candidate in the cursor.
5. Stop after 5 batches with a partial page and a cursor, so a query with sparse access cannot scan the whole tenant in one request.

No total count is returned, so unreadable matches are never revealed. The 1,000,000-node perf test runs against compose with Pyloros co-located.

### D-3.5 Annotations and comments

- Annotation anchors are validated by a domain enum `Anchor { TextRange, BBox, TimeRange }` with serde tagging matching the architecture doc's JSON. `version_id` is set from the node's current version at creation. `on_current_version` is computed on read.
- Comments follow the architecture doc's `comments(id, node_id, thread_id, parent_id, …)`. A reply to a reply is normalized to the root before insert. Mentions are parsed from the body. The mentioned users are checked with one `check_bulk` for `read`, and the request fails with 422 before any write.
- Bodies are stored as given. Sanitizing is the client's job: the web app renders Markdown without raw HTML. Events never carry bodies.

### D-3.6 Web (D11)

- New view models: `PreviewVM` (type routing), `MetadataPanelVM`, `SchemaFormVM` (JSON Schema → field descriptors; the generated form covers string, number, integer, boolean, enum, date, array of primitives, and nested objects to depth 2, with a JSON fallback beyond), `AnnotationLayerVM`, `CommentsVM` and `SearchVM` (with an AST-level suggestion helper shared with the parser's token list exported in the OpenAPI extension `x-filter-fields`).
- PDF rendering uses pdf.js in a worker. Markdown uses a renderer with raw HTML disabled. Images, audio and video use object URLs from the streamed download. Previews never execute file content in the app origin; HTML files are not previewed.

## Risks / Trade-offs

| Risk | Mitigation |
| --- | --- |
| Search scans many unreadable candidates for users with narrow access | Parent-readable shortcut, batch cap of 5 per request with a continuation cursor, perf test with a narrow-access user profile |
| Token theft from the browser (XSS), register item for phase 1, widened by previews | Raw HTML disabled in Markdown, pdf.js in a worker, no HTML preview, strict CSP kept; a Playwright test asserts that a script inside Markdown does not execute |
| JSONB range queries bypass the GIN index | Equality-first compilation; the perf test includes range terms; expression indexes can be added per hot namespace without spec change |
| Schema evolution breaks existing documents | Documents keep the schema version they were validated against; only new writes use the latest version |
| Filter language injection | Bound parameters only, key-path allowlist regex, fuzz target in CI |
| Hook namespaces written by users | Namespace ownership enforced in the use case by caller kind, with a test per interface once phases 4a, 4b and 5 add callers |
