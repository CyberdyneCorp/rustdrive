# Tasks

## 1. Metadata store

- [ ] 1.1 Add migrations for `metadata` and `metadata_schemas` with the GIN and btree indexes; verify with `sqlx migrate run` and `EXPLAIN` showing the GIN index for an `@>` query
- [ ] 1.2 Implement `MetadataRepo` and the get, put, merge-patch and delete use cases with the 64 KiB limit and ETag `If-Match`; verify with integration tests for write/read, merge patch, 413 and 412
- [ ] 1.3 Enforce `read`/`write` permissions and namespace ownership by caller kind (`User`, `Hook`, `System`); verify with tests for viewer → 403 and user → `hook.*` 403
- [ ] 1.4 Keep metadata across new versions, restore, rename and move, and copy it on node copy; verify with integration tests for each operation
- [ ] 1.5 Emit `metadata.updated` with changed top-level keys and no values; verify with change-feed assertions
- [ ] 1.6 Expose `?fields=metadata` on `GET /v1/files/{id}` and `?fields=labels` on get, listing and search (expansions returned only when named, D-3.7 C10); verify that only readable namespaces are returned and that a page of labels is one query
- [ ] 1.7 Document the metadata API in `docs/api/metadata.md`; verify the examples run with `curl` against compose

## 2. JSON Schemas

- [ ] 2.1 Implement schema registration with versioning, admin-only; verify with tests for a new version on re-register and member → 403
- [ ] 2.2 Validate writes against the latest schema version and return 422 with JSON Pointer violations; verify with the valid/invalid `legal.contract` tests
- [ ] 2.3 Record `schema_version` per document and keep it on schema updates; verify with a test that registers v2 and reads an old document's version
- [ ] 2.4 Document schemas in `docs/api/metadata-schemas.md` (linked from `docs/api/metadata.md`); verify the example schema validates the example document

## 3. Labels

- [ ] 3.1 Add migrations for `labels` and `node_labels`; implement the catalog CRUD with the case-insensitive unique name and role rules; verify with tests for create, 409 duplicate and guest → 403
- [ ] 3.2 Implement attach/detach with `write` permission, copy-on-copy and survival across versions; verify with tests including viewer → 403 and unknown label → 404
- [ ] 3.3 Emit `metadata.updated` with namespace `system.labels`; verify with a change-feed assertion
- [ ] 3.4 Document labels in `docs/api/labels.md`; verify the examples run against compose

## 4. Annotations

- [ ] 4.1 Add the `annotations` migration and the `Anchor` domain enum with validation; verify with unit tests for each anchor type and each 422 case
- [ ] 4.2 Implement create, list (with `version` and `resolved` filters and `on_current_version`), update by the author, resolve/reopen and delete; verify with integration tests including viewer → 403 and non-author edit → 403
- [ ] 4.3 Verify that annotations survive a new version with an integration test that uploads version 2 and lists them
- [ ] 4.4 Emit `annotation.*` events without bodies; verify with change-feed assertions
- [ ] 4.5 Document annotations in `docs/api/annotations.md`; verify the examples run against compose

## 5. Comments

- [ ] 5.1 Add the `comments` migration; implement threads, one-level replies with normalization to the root, list with pagination and `resolved` filter; verify with integration tests
- [ ] 5.2 Implement edit and delete (author), delete by manager, root deletion keeping replies, resolve/reopen; verify with one test per rule including non-author edit → 403
- [ ] 5.3 Parse mentions (at most 20) and reject mentions of non-members and of users without `read`, one concurrent check per mentioned user through `AuthzPort::readers_among` (D-3.7 C7); verify with the 422 test that leaves no row
- [ ] 5.4 Emit `comment.*` events with mentioned users and no body; verify with change-feed assertions
- [ ] 5.5 Document comments in `docs/api/comments.md`; verify the examples run against compose

## 6. Search

- [ ] 6.1 Implement the filter-language parser in `domain` with spans, limits and key-path validation; verify with unit tests for every term type, the error-offset cases, and a property test for print → parse round trips
- [ ] 6.2 Add a `cargo fuzz` target for the parser; verify it runs 10 minutes in CI without a crash
- [ ] 6.3 Implement the Postgres `SearchIndex` compiler with bound parameters only; verify with the injection test and an `EXPLAIN` check that equality metadata terms use the GIN index
- [ ] 6.4 Implement the authz-filtered pagination loop (search scope from readable drives and share roots, `readable_nodes` confirmation in `check_bulk` chunks, batch cap, signed page token; D-3.4); verify with the unreadable-match and shared-match tests and a no-count assertion on the response
- [ ] 6.5 Add a trigram index on `nodes.name` for `name ~`; verify with `EXPLAIN`
- [ ] 6.6 Add the search perf test on a seeded 1,000,000-node tenant (broad-access and narrow-access users); verify p95 < 500 ms for the first page
- [ ] 6.7 Document the filter language in `docs/api/search.md` and export the field list as `x-filter-fields` in OpenAPI; verify that a docs test parses every example in the doc

## 7. Web metadata screens

- [ ] 7.1 Regenerate the API client; verify `svelte-check` passes
- [ ] 7.2 Build `PreviewVM` and preview views (image, PDF via pdf.js worker, text, Markdown without raw HTML, audio, video, fallback); verify with Vitest view-model tests and a Testing Library test that a script in Markdown is not in the DOM
- [ ] 7.3 Build `MetadataPanelVM` and `SchemaFormVM` with the JSON fallback and 412/422 handling; verify with Vitest tests for the enum select, required field and conflict cases
- [ ] 7.4 Build `AnnotationLayerVM` and the text, box and timeline tools; verify with Vitest tests for normalized coordinates and older-version marking
- [ ] 7.5 Build `CommentsVM` with threads, mentions limited to readers, and live updates from the change feed; verify with a Vitest test feeding a fake `comment.created` event
- [ ] 7.6 Build label chips and `SearchVM` with field suggestions and error positions; verify with Vitest tests for the error-offset case
- [ ] 7.7 Document the preview, metadata, comments and search screens in `web/README.md`; verify that the steps match the running app

## 8. Exit gate

- [ ] 8.1 Metadata survives new versions: the integration test uploads three versions and restores the first, with metadata, labels and annotations unchanged throughout
- [ ] 8.2 Search respects authz: the authz matrix is extended with search queries per role and passes in CI against the pinned Pyloros image
- [ ] 8.3 Search perf test passes in CI
- [ ] 8.4 Playwright flows pass against compose: edit schema-backed metadata, annotate a PDF page, comment with a mention, label a file and find it by search, and see an unreadable file absent from a second user's results
- [ ] 8.5 `openspec validate --all --strict`, `cargo clippy -D warnings`, `cargo test` and the web test suite pass; ROADMAP.md phase 3 marked done
- [ ] 8.6 Remove the `NotWired` defaults of the phase-3 `Tx` accessors (`metadata`, `metadata_schemas`, `labels`, `annotations`, `comments`) and, with phase-2 task 8.6 done, `application/src/not_wired.rs`; verify the workspace builds (D-3.7 C2)
