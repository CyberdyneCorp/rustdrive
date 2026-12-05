# Phase 3 (metadata and search): parallel work-stream plan

Written after phase 2 waves 1–3 merged (main `670441e`; phase-2 wave 4, the exit gate, is still open). It maps `tasks.md` onto waves and streams, the same way `phase-2-sharing-authz/streams.md` did, and records where the design no longer matches the code that phase 2 actually shipped.

## 0. Decisions taken before wave 1

W1-CORE writes these into `design.md` (D-3.7) and the spec deltas. Every other stream treats them as fixed.

| # | Decision |
|---|---|
| C1 | **Migrations**: W1-CORE owns 0500–0549 and creates every phase-3 table (`metadata`, `metadata_schemas`, `labels`, `node_labels`, `annotations`, `comments`, `comment_mentions`) and `CREATE EXTENSION pg_trgm`. Every table carries `tenant_id` and references `nodes (tenant_id, id)` `ON DELETE CASCADE`, so the phase-1 purge and the quarantine sweep need no change. `annotations.version_id` has no foreign key (an annotation outlives a deleted version). Reserved ranges: W2-METADATA 0550–0559, W2-SCHEMAS 0560–0569, W2-LABELS 0570–0579, W2-ANNOTATIONS 0580–0589, W2-COMMENTS 0590–0599, W2-QUERY 0600–0619, W3-SEARCH 0620–0639, W4-E2E 0640–0649. |
| C2 | **Ports.** New transactional repositories are `Tx` accessors with 501 placeholder defaults (`metadata`, `metadata_schemas`, `labels`, `annotations`, `comments`), exactly like phase 2. `SearchIndex` and `SchemaValidator` are `Services` ports. Phase-2 task 8.6 removes only the phase-2 defaults; phase-3 task 8.6 removes the rest, with the placeholder module, so the five accessors are required `Tx` methods. |
| C3 | **Caller kind** is `domain::MetadataWriter { User, Hook(HookName), System }`, a use-case argument, not a `RequestContext` field. The namespace write rule is a pure domain function. HTTP always passes `User`; phases 4a, 4b and 5 pass theirs. |
| C4 | **Namespaces are exactly two segments** (`legal.contract`), so `metadata.<a>.<b>.<key path>` is unambiguous in the filter language. `system.labels` is virtual (events only): never stored, `GET` 404, writes 403. |
| C5 | **ETag** = hash of `(node_id, namespace, revision)`, `revision` bumped per write (not `updated_at`: the microsecond-precision bugs of phase-2 wave 3). **Copy**: W1-CORE adds `tx.metadata().copy_node(..)` and `tx.labels().copy_node(..)` to `usecases/tree/copy.rs::copy_one` and the fakes; W2-METADATA and W2-LABELS implement the Postgres side. No other stream edits phase-1/2 use cases. |
| C6 | **Events.** `metadata.updated`, `annotation.created|updated|resolved|reopened|deleted`, `comment.created|updated|deleted|resolved|reopened` are `Readers` kinds; the two `*.deleted` are always audited. `metadata_schema.registered` and `label.created|updated|deleted` are `Hidden` and audited. A label deletion detaches it and writes one `metadata.updated` (`system.labels`) per affected node in the same transaction. Events never carry bodies or metadata values. |
| C7 | **Mentions**: `@` + `[A-Za-z0-9._:-]{1,255}`, ≤ 20 distinct per comment, each a tenant member (`MemberDirectory::find`) and a reader. A `BulkCheck` is for one user, so `AuthzPort` gains `readers_among(ctx, node, users) -> Vec<bool>`: `RebacAuthz` sends one `check` per user concurrently through `CachedRebac`; the Postgres fallback applies its membership rule. W1-CORE implements it on all three. Annotations and comments attach to files only (folder or shortcut → 400 `invalid_request`). |
| C8 | **Search respects ReBAC by scope, then by check** (design D-3.4). The use case builds `SearchScope { drives, roots }` from `AuthzPort::readable_drives` and the caller's `share_index` subjects (user, groups, organization; ≤ 10,000 rows), drops roots inside a readable drive, and hands it to `SearchIndex`. The model has no exclusion, so every scoped node is readable unless a grant changed since; each batch of 200 candidates is still confirmed with `AuthzPort::readable_nodes` (`check_bulk` per 100). Five batches per request at most, no counts. W1-CORE moves the subject-list helper from `usecases/sharing/shared_with_me.rs` to `usecases/subjects.rs`. |
| C9 | **Search API** is `GET /v1/files?q=`: exactly one of `parentId` and `q` (400 otherwise); with `q`, `trashed` and `foldersFirst` answer 400 (use the terms). `OrderBy` gains `createdTime`; search defaults to `modifiedTime` descending, `pageSize` 50 (max 100). The signed page token binds `q`, `orderBy`, `descending`. The `owner` term matches `created_by`. |
| C10 | **Expansions**: `metadata` and `labels` are returned only when named in `fields`. `labels` on get, listing and search (one batched `LabelRepo::labels_of(nodes)` per page); `metadata` on `GET /v1/files/{id}` only. |
| C11 | **Perf and fuzz**: `crates/bin/rustdrive/tests/search_perf.rs` follows `listing_perf.rs` (set-based 1,000,000-node seed, instant graph in CI, live Pyloros when its variables are set). Fuzzing is a `cargo fuzz` crate in `fuzz/` (not a workspace member) run by a new `.github/workflows/fuzz.yml`, 10 minutes on PRs touching `crates/domain/src/search/**` and nightly. |
| C12 | **Error codes** (W1-CORE adds all): `invalid_query` (400, `offset`), `schema_violation` (422, `violations[{pointer,message}]`), `invalid_anchor` (422), `invalid_mention` (422, `users`). Reused: `name_conflict` 409 for a duplicate label, `payload_too_large` 413, `precondition_failed` 412. |
| C13 | **Admin**: new product permission `drive.admin.metadata_schemas` (admin role table). Labels by role per the labels spec; renaming, recoloring and deleting a label need the `rustdrive:admin` scope. |
| C14 | **Web contracts**: W1-WEB adds `pdfjs-dist` and a Markdown renderer with raw HTML disabled, the CSP additions in `deploy/web/Caddyfile` (`worker-src 'self'`, `blob:` for `img-src` and `media-src`; `script-src` unchanged), and for every phase-3 area the model interface, app types and fake, wired in `di.ts` to HTTP implementations that throw until wave 3 fills them. |
| C15 | **Quarantine (B9) and A15 unchanged**: everything keyed by a node answers 404 for a quarantined or unreadable node through `TreeRepo`/`AuthzPort`; `SearchIndex` reads `nodes` directly, so its SQL excludes `quarantined` itself. |

## 1. Conventions (unchanged from phases 1–2 unless listed)

The phase-1 and phase-2 conventions hold: one port per file, fakes per port, `UnitOfWork`, `AppError` codes, contract-first route stubs (501) with final DTOs in `api-types`, the generated `openapi/rustdrive.json`, the sqlx offline cache, one CI workflow per concern, clippy cognitive complexity ≤ 15, and `--no-ff` merges into `p3/wave-N`.

Additions:

| Topic | Rule |
|---|---|
| New ports | `MetadataRepo`, `MetadataSchemaRepo`, `SchemaValidator`, `LabelRepo`, `AnnotationRepo`, `CommentRepo`, `SearchIndex`; `AuthzPort::readers_among`. Each has one owning stream for its implementation. |
| Domain modules | `domain/src/{metadata,label,annotation,comment}.rs` (W1-CORE); `domain/src/search/{ast,fields}.rs` (W1-CORE: `FilterAst` with spans, the field catalog that feeds the parser, the compiler and `x-filter-fields`); `domain/src/search/{lexer,parser,printer}.rs` (W2-QUERY). |
| Routes | One file per area: `routes/{metadata,metadata_schemas,labels,file_labels,annotations,comments}.rs`. Search stays in `routes/files.rs` (`list_files` dispatches on `q`), owned by W3-SEARCH. |
| Use cases | One folder per area: `usecases/{metadata,metadata_schemas,labels,annotations,comments,search}/**`. |
| Postgres | One file per port: `postgres/src/{metadata,metadata_schemas,labels,annotations,comments}.rs`, `postgres/src/search/**` (compiler + `SearchIndex`). |
| Workspace deps | W1-CORE pre-declares `jsonschema` (draft 2020-12, `default-features = false`: no remote `$ref` retrieval) and locks it through `rustdrive-application`; RFC 7396 merge is in-house (`domain::metadata::merge_patch`); `libfuzzer-sys` is declared by `fuzz/` itself. `proptest` and `moka` exist. |
| CI | New `fuzz.yml` (W2-QUERY). The search perf step goes into `ci.yml`'s `test` job next to the listing perf step (W3-SEARCH, one step). The `smoke` job gains the new docs (each docs stream adds its file to `scripts/smoke/`). |
| Web | Model code per area: `web/src/lib/models/{metadata,labels,annotations,comments,search}/**`; view models and views per area under `web/src/lib/{viewmodels,views}/<area>/**`. Only W1-WEB edits `di.ts`, `package.json` and the Caddyfile. |

## 2. Waves and streams

### Wave 1: contracts and the preview (2 streams)

**W1-CORE: domain, ports, schema, route stubs, client** (critical path)
- Tasks: 1.1, 4.1, 7.1; the schema parts of 3.1 and 5.1; the export part of 6.7 (`x-filter-fields` from the field catalog); the decisions above written into `design.md`.
- Owns:
  - `crates/domain/**` additions: `Namespace` (C4), `MetadataWriter` and the write rule (C3), `MetadataDoc` (64 KiB limit), `LabelName`/`LabelColor`, `Anchor { TextRange, BBox, TimeRange }` with validation (4.1), `Annotation`, `Comment`, `Mention` parsing rules (C7), `search/{ast,fields}.rs`, the new `EventKind`s (C6), `Permission::AdminMetadataSchemas` (C13).
  - `crates/application/src/{ports,fakes}/**` for every port in section 1; the `Tx` accessors with placeholder defaults; `AuthzPort::readers_among` on the fake, `RebacAuthz` and the Postgres fallback; `usecases/subjects.rs` (C8); the two copy calls in `usecases/tree/copy.rs` (C5); empty `usecases/<area>/mod.rs` per area; the new `ErrorCode`s (C12).
  - `migrations/0500–0549`.
  - `crates/api-types/**` DTOs; route stubs (501) for every phase-3 endpoint including the `q`, `createdTime` and optional-`parentId` changes to `ListFilesQuery` (and the 400 for a missing `parentId` in `routes/files.rs`, which W3-SEARCH owns from wave 3); `interfaces/http/src/{error.rs mapping, openapi.rs x-filter-fields}`; the regenerated OpenAPI document.
  - `crates/client/src/{metadata,labels,annotations,comments,search}.rs` and `web/src/lib/api/generated` (7.1).
  - `config.rs` sections (`metadata.max_doc_bytes`, `search.batch_size`, `search.max_batches`, `search.max_share_roots`) with `docs/operations.md` rows.
- Verify: anchor unit tests for each type and each 422 case (4.1); migrations apply twice cleanly and `EXPLAIN` of an `@>` query on `metadata.doc` uses the GIN index (1.1); fakes pass the port unit tests; new `/v1/*` stubs return 501; `readers_among` tests on fake and `RebacAuthz`; the copy tests still pass with the new calls on fakes; `svelte-check` against the regenerated client; clippy, the dependency-direction script, `openspec validate --strict`.
- Risk: `SearchIndex`, `FilterAst` and `SearchScope` shape both the compiler and the search loop. Review them before merging.

**W1-WEB: preview and web contracts**
- Tasks: 7.2; the web contracts of C14.
- Owns `web/src/lib/{viewmodels,views}/preview/**`, the preview route under `web/src/routes/drives/[driveId]/files/**`, `web/src/lib/models/{metadata,labels,annotations,comments,search}/{types,*Api,Fake*}.ts` (interfaces, app types, fakes, throwing HTTP stubs), `web/src/lib/di.ts`, `web/package.json`, and the CSP lines of `deploy/web/Caddyfile`.
- Depends on nothing in Rust: previews stream from the existing download endpoint.
- Verify: Vitest `PreviewVM` type routing (image, PDF, text, Markdown, audio, video, fallback, no HTML preview); Testing Library test that a `<script>` in Markdown is not in the DOM; pdf.js runs in a worker; `npm run check`, lint.

### Wave 2: features and the query engine (6 streams, parallel)

| Stream | Tasks | Owns exclusively | Verify | Risks |
|---|---|---|---|---|
| **W2-METADATA** | 1.2, 1.3, 1.4, 1.5, 1.7 | `usecases/metadata/**` (get, put, merge patch, delete; calls `SchemaValidator` and stores the version it returns); `postgres/src/metadata.rs` incl. `copy_node`; `routes/metadata.rs`; `docs/api/metadata.md` (links to `metadata-schemas.md`), `scripts/smoke/metadata.sh`; migrations 0550–0559 | Write/read, merge patch, 413 keeps the old doc, 412 on stale `If-Match`; viewer → 403, user → `hook.*` 403, `system.labels` 403; metadata kept across new version, restore, rename, move, copied on copy; `metadata.updated` with changed top-level keys and no values | Merge patch on a schema-backed namespace validates the merged result, not the patch |
| **W2-SCHEMAS** | 2.1, 2.2, 2.3, 2.4 | `usecases/metadata_schemas/**`; `application/src/metadata_schemas/validator.rs` (`jsonschema`, compiled schemas cached per `(tenant, namespace, version)` in `moka`); `postgres/src/metadata_schemas.rs`; `routes/metadata_schemas.rs`; `docs/api/metadata-schemas.md` | Re-register → v2; member → 403; valid/invalid `legal.contract` with `/status` in `violations`; an old document keeps schema version 1 after v2 is registered; the doc's example schema validates the doc's example document | Its HTTP 422 and version tests go through W2-METADATA's `PUT`: merge W2-METADATA first, then rebase and land these tests. A schema that is itself invalid is rejected at registration (422) |
| **W2-LABELS** | 3.1, 3.2, 3.3, 3.4 | `usecases/labels/**`; `postgres/src/labels.rs` incl. `copy_node` and `labels_of`; `routes/{labels,file_labels}.rs`; `docs/api/labels.md`, `scripts/smoke/labels.sh`; migrations 0570–0579 | Create, 409 on `Finance` vs `finance`, guest → 403, member cannot rename/delete; attach/detach, viewer → 403, unknown label → 404; copy-on-copy; survives versions; `metadata.updated` with `system.labels`; delete detaches with one event per node | Label deletion on a label used by many nodes is one large transaction (C6): test with 10,000 nodes |
| **W2-ANNOTATIONS** | 4.2, 4.3, 4.4, 4.5 | `usecases/annotations/**`; `postgres/src/annotations.rs`; `routes/annotations.rs`; `docs/api/annotations.md`, `scripts/smoke/annotations.sh`; migrations 0580–0589 | Create with the current version id; list with `version` and `resolved` filters and `on_current_version`; author-only edit, any commenter resolves, author or manager deletes; viewer → 403; survives version 2; `annotation.*` events without bodies | — |
| **W2-COMMENTS** | 5.1, 5.2, 5.3, 5.4, 5.5 | `usecases/comments/**`; `postgres/src/comments.rs` (incl. `comment_mentions`); `routes/comments.rs`; `docs/api/comments.md`, `scripts/smoke/comments.sh`; migrations 0590–0599 | Thread + reply, reply-to-reply normalized to the root, newest-first pagination, `resolved` filter; one test per edit/delete rule incl. root deletion keeping replies; mention of a non-reader → 422 naming the user and no row; `comment.*` events with mentioned users and no body | Mention checks are N single checks (C7): keep the 20-mention cap |
| **W2-QUERY** | 6.1, 6.2, 6.3, 6.5 | `domain/src/search/{lexer,parser,printer}.rs` and the proptest; `fuzz/**`, `.github/workflows/fuzz.yml`; `postgres/src/search/**` (AST → SQL with numbered placeholders only, key paths as `text[]`, `SearchIndex::candidates(scope, ast, order, after, limit)`); migrations 0600–0619 (trigram index on `nodes.name`, any expression indexes) | Every term type, error offsets (unclosed parenthesis), 2,000-char and 20-term limits, key-path regex, print → parse round trip; fuzz 10 min clean; injection test (`x' OR 1=1 --` matches nothing); `EXPLAIN` shows GIN for metadata equality and trigram for `name ~`; scope and quarantine filters in the SQL | The compiler is tested with hand-built ASTs so it does not wait for the parser; both use only W1-CORE's `ast.rs` and `fields.rs` |

### Wave 3: search and the web screens (4 streams, parallel)

| Stream | Tasks | Owns exclusively | Verify |
|---|---|---|---|
| **W3-SEARCH** | 1.6, 6.4, 6.6, 6.7 | `usecases/search/**` (scope, batches, `readable_nodes` confirmation, cap, token); `routes/files.rs` (`q` dispatch, `fields=metadata|labels` expansions); `http/tests/authz_matrix.rs` search rows; `crates/bin/rustdrive/tests/search_perf.rs` and its `ci.yml` step; `docs/api/search.md` and its docs test; migrations 0620–0639 | Unreadable match hidden, match visible after a share (user, group, org), revoked-before-search hidden, no count in the response, partial page with a token after 5 batches; `fields=metadata` returns only readable namespaces and `fields=labels` is one query per page (and the labels spec's "attach a label, `GET ?fields=labels` includes `finance`" scenario, and `docs/api/labels.md`'s pending sentences on `fields=labels` and `label:`); first-page p95 < 500 ms on 1,000,000 nodes, broad and narrow users; every example in `docs/api/search.md` parses |
| **W3-WEB-METADATA** | 7.3 | `web/src/lib/models/metadata/http*`; `web/src/lib/{viewmodels,views}/metadata/**` (`MetadataPanelVM`, `SchemaFormVM`, JSON fallback) | Vitest: enum → select, required field cleared → error and save disabled, 412 keeps input and offers reload, 422 maps pointers to fields, viewer read-only |
| **W3-WEB-NOTES** | 7.4, 7.5 | `web/src/lib/models/{annotations,comments}/http*`; `web/src/lib/{viewmodels,views}/{annotations,comments}/**` (`AnnotationLayerVM`, text/box/timeline tools, `CommentsVM`) | Vitest: normalized coordinates, older-version marking, mentions offered only from readers, a fake `comment.created` from the change feed appears live |
| **W3-WEB-SEARCH** | 7.6 | `web/src/lib/models/{labels,search}/http*`; `web/src/lib/{viewmodels,views}/{labels,search}/**` (label chips, attach/detach, `SearchVM` with `x-filter-fields` suggestions); the search box slot in the drive browser view | Vitest: error offset from a 400 marks the position, suggestions from `x-filter-fields`, results reuse the list and grid views |

### Wave 4: integration and exit gate (1 stream)

- **W4-E2E**: tasks 7.7, 8.1–8.6.
- Owns `web/tests/e2e/metadata*`, `web/README.md` (metadata section), `ROADMAP.md` (phase 3 marked done), the placeholder module and the `Tx` accessor defaults (8.6), migrations 0640–0649.
- Verify: three versions and a restore keep metadata, labels and annotations (8.1); the search rows of the authz matrix against the pinned Pyloros image (8.2); the search perf step (8.3); the Playwright flows (schema-backed edit, PDF annotation, comment with a mention, label then find, unreadable file absent for a second user) (8.4); the full gate (8.5); the workspace builds without the placeholder defaults (8.6).

Critical path: W1-CORE → W2-QUERY → W3-SEARCH → W4-E2E. W2-METADATA → W2-SCHEMAS (merge order inside wave 2) is the second-longest chain. Peak parallelism is 6 agents in wave 2 and 4 in wave 3.

## 3. External prerequisites

| Item | Tasks | What is needed |
|---|---|---|
| `PYLOROS_READ_TOKEN` repository secret | 8.2, 8.4; the live-Pyloros variant of 6.6 | As in phase 2 (B6). Without it the search rows of the authz matrix and the Playwright flows skip, and 8.2 and 8.4 cannot be ticked |
| Phase-2 exit gate | 8.6 | Phase-2 task 8.6 removes the phase-2 placeholder defaults first; phase-3 8.6 then deletes the placeholder module. If phase 2 also removes the Postgres authz fallback (B1), W1-CORE's `readers_among` on it goes with it |
| CI time | 6.2, 6.6 | 10 fuzz minutes per parser PR, and a 1,000,000-node seed in the `test` job (set-based `INSERT … SELECT generate_series`, target under 60 s); move the perf step to `nightly.yml` if the job exceeds its budget |
| Docker Desktop (local) | 1.7, 3.4, 4.5, 5.5, 7.7, 8.4 | The compose-based doc examples and Playwright flows need the local stack |

## 4. Design deltas found while planning

1. **D-3.1 named "AuthzPort / existing Pyloros adapter / check_bulk".** Phase 2 answers `AuthzPort` with `RebacAuthz` over `RebacPort`. Search uses `readable_nodes`; mentions need the new `readers_among` (C7).
2. **D-3.4 scanned the whole tenant and filtered.** A narrow-access user would exhaust the 5-batch cap on unreadable candidates and see empty pages. Resolved by scoping candidates to readable drives and share roots first (C8).
3. **D-3.5 checked mentions with one `check_bulk`.** A bulk check is for one user; mentions are several users. Resolved by C7.
4. **No caller kind exists** in `RequestContext`. Resolved by C3.
5. **Dotted namespaces made `metadata.a.b.c` ambiguous.** Resolved by C4 (spec delta updated).
6. **`GET /v1/files` requires `parentId`, and its `orderBy` values are `name|modifiedTime|size` with `descending`**, not the spec's `modified desc`. Resolved by C9 (spec delta updated).
7. **`fields` is a projection, not an expansion.** Resolved by C10.
8. **The architecture's tables have no `tenant_id`**, while every phase-1/2 table keys on it. Resolved by C1.
9. **Phase-2 task 8.6 removes the placeholder module.** Phase 3 reuses the pattern; C2 and the new task 8.6 sequence the removal.
