# Phase 1 (core drive): parallel work-stream plan

## 0. Decisions taken before wave 1

These resolve the ambiguities in section 4. W1-CORE writes them into `design.md` and adjusts the spec deltas; every other stream treats them as fixed.

| # | Decision |
|---|---|
| A1 | `application → crypto` is allowed: crypto is a pure crate with no I/O. The dependency script allows it. |
| A2 | Migrations stay forward-only (sqlx simple). Task 1.3 verifies "applies cleanly, and a second run applies nothing" instead of revert. |
| A3 | Audit: the commit transaction writes an event flagged `audited`; a singleton audit writer appends the hash-chain entry asynchronously. Only the audit writer's DB role may INSERT into `audit_log`; it uses `database.audit_url` (defaults to `database.url` in dev). Spec wording "in the same transaction" changes accordingly. |
| A4 | Effective permissions = static role → permission table ∪ the `org_permissions` claim. Names: `drive.create_shared`, `drive.admin.audit`, `drive.admin.keys`, `drive.admin.jobs`. |
| A5 | Denials emit an `authz.denied` event, excluded from the change feed and audited in the caller's resolved tenant. |
| A6 | `ensure_path` lives in application and is tested there only; no path-based endpoint in phase 1. |
| A7 | tus chunks must be a multiple of 5 MiB except the last (413/400 otherwise, advertised in OPTIONS). tus uploads use a random DEK and dedup by locator at commit; convergent DEKs apply to simple uploads only. |
| A8 | Locator and object key are distinct HMACs under distinct tenant secrets. |
| A9 | DTOs live in a new pure crate `crates/api-types` (serde + utoipa), used by `http` and `client`. The client is hand-written on those types; `openapi/rustdrive.json` (3.1) is generated and diff-checked. |
| A10 | Metrics: `metrics` + `metrics-exporter-prometheus`, served at `/metrics` on `observability.metrics_addr` (default `127.0.0.1:9464`) by every role. |
| A11 | W1 adds `node_stars`, `tenant_keks`, `key_rotations`, and an `xid8` column on `events` (default `pg_current_xact_id()`). |
| A12 | Guests get no personal drive. |
| A13 | Restoring a node whose parent is gone or trashed restores it to the drive root (with the conflict suffix). |
| A14 | Idempotency-Key stores only JSON create responses (≤ 64 KiB); upload and streaming POSTs ignore the header. |
| A15 | A caller who cannot read a node gets 404; one who can read it but lacks the needed permission gets 403. |

## 1. Conventions every stream follows (decided and landed by W1-CORE)

| Topic | Rule |
|---|---|
| Ports | One narrow trait per file under `crates/application/src/ports/` (e.g. `TreeRepo`, `VersionWriter`, `VersionHistory`, `BlobRepo`, `UploadRepo`, `DriveRepo`, `TenantRepo`, `EventWriter`, `EventReader`, `JobQueue`, `SingletonLock`, `AuditLog`, `Kms`, `AuthPort`, `AuthzPort`, `HookRunner`, `Clock`, `IdGen`, `IdempotencyStore`). Each trait has exactly one owning stream for its Postgres impl, in its own file `crates/adapters/postgres/src/<port>.rs`. The design's single `MetadataRepo` is split on purpose, because a trait impl must be one block in one file. |
| Transactions | W1 defines a `UnitOfWork`/`Tx` abstraction that gives access to the repos above inside one DB transaction. This covers commit = blob + version + node + event + jobs. It is the most important W1 decision. |
| Fakes | In-memory fakes in `crates/application/src/fakes/<port>.rs`, written by W1. A stream may extend only the fake for its own port. |
| Errors | `AppError` lives in application and carries a stable `code` enum with every phase-1 code: `not_found`, `name_conflict`, `cycle`, `depth_limit`, `precondition_failed`, `insufficient_scope`, `forbidden`, `content_destroyed`, `cursor_expired`, `offset_mismatch`, `payload_too_large`, `idempotency_mismatch`, `role_claims_missing`, `missing_org`, `integrity`. One `ApiError → problem+json` mapper lives in `interfaces/http/src/error.rs`. Phase 0's `Problem` gets a `code` field. |
| Request context | `RequestContext { tenant, subject, roles, permissions, scopes }` lives in application. The HTTP extractor `Authenticated` sits in `http/src/auth/extractor.rs` and calls `AuthPort`. Each route declares its scope through a typed extractor param (`RequireScope<Write>`), so W2-AUTH never edits route files. |
| Routes (contract-first) | W1 adds every phase-1 endpoint as a utoipa-annotated stub that returns 501, with final DTOs. There is one file per area: `routes/{files_create,files_upload,files,content,uploads,versions,trash,drives,changes,admin_audit,admin_keys,admin_jobs}.rs`. Use utoipa-axum `OpenApiRouter` so registration is in `routes/mod.rs` only (W1). Streams replace handler bodies in their own files. |
| `POST /v1/files` | It does two things (create folder/shortcut and simple upload). W1 adds a content-type dispatcher that delegates to `files_create.rs` (tree) or `files_upload.rs` (upload). |
| OpenAPI file | `openapi/rustdrive.json` is generated. Never hand-merge it. After each merge, regenerate it and commit. |
| Migrations | sqlx simple migrations named `NNNN_desc.sql`. Merged migrations are never edited (sqlx checksums). W1 owns 0002–0099 and creates **all** phase-1 tables. Reserved ranges: W2-AUDIT 0100–0109, W2-JOBS 0110–0119, W2-CONV 0120–0129, W2-TENANCY 0130–0139, W2-CONTENT 0140–0149, W3-TREE 0200–0219, W3-UPLOAD 0220–0239, W3-VERSIONS 0240–0249, W3-FEED 0250–0259, W3-KEYS 0260–0269, W4 0300+. Ranges are for indexes and grants found to be missing; adding a new table outside W1 needs justification. |
| sqlx | Use `query!` with the offline `.sqlx/` cache (one file per query hash, so merges are clean). Each stream runs `cargo sqlx prepare --workspace` before merging. |
| Cargo | W1 pre-declares `[workspace.dependencies]` for everything phase 1 needs (chacha20poly1305, aes-gcm, hkdf, hmac, sha2 (serializable state), zeroize, proptest, jsonwebtoken, utoipa, utoipa-axum, serde_json_canonicalizer, ed25519-dalek, vaultrs or reqwest, metrics, metrics-exporter-prometheus). W1 also creates the empty `crates/adapters/kms` crate. After that nobody edits `members`. On a `Cargo.lock` conflict, take either side and run `cargo check`. |
| Binary | W1 adds every phase-1 config section with defaults, with the keys documented in `docs/operations.md` (the phase-0 test compares the two). W1 also adds `wiring/<port>.rs` (one file per adapter) and the `admin {keys rotate, keys shred, audit verify}` subcommand skeleton that dispatches to `admin/keys.rs` and `admin/audit.rs`. |
| CI | One workflow file per concern, so streams never edit the same YAML: `ci.yml` (W1-OPS), `openapi.yml` (W2-CLIENT), `web.yml` (W1-WEB), `nightly.yml` (W4). Smoke scripts are split: `scripts/smoke/files.sh`, `scripts/smoke/changes.sh`. |
| Dependency rule | `application → crypto` is not allowed by `scripts/check_dependency_direction.py` today. W1 must choose: (a) allow it, because crypto is pure with no I/O (recommended), or (b) add a `ContentCipher` port. `rustdrive-kms` under `crates/adapters/` is classified as an adapter automatically. |

## 2. Waves and streams

### Wave 1: shared contracts plus independent leaves (4 streams)

**W1-CORE: domain, ports, schema and HTTP skeleton** (critical path, one agent)
- Tasks: 1.1, 1.2, 1.3, plus the scaffolding needed by 5.1 / 4.5 / 7.6.
- Owns:
  - `crates/domain/**` (Tenant, Drive, Node, Version, Blob, Event + `EventKind`, Permission/Role/Scope enums, the name-uniqueness, cycle and depth policies)
  - `crates/application/src/{ports,fakes,context.rs,error.rs,uow.rs}`, `usecases/mod.rs` (empty module per area)
  - `migrations/0002–0099`
  - `crates/adapters/postgres/src/{lib.rs restructure, tx.rs, events_write.rs}`
  - `crates/interfaces/http/src/{error.rs,problem.rs,state.rs,openapi.rs,auth/extractor.rs (trait-driven),routes/**stubs,metrics.rs skeleton}`
  - `openapi/rustdrive.json` plus the generator
  - `crates/bin/rustdrive/src/{config.rs,main.rs,wiring/**,admin/** stubs}`, `docs/operations.md`
  - workspace `Cargo.toml`, `crates/adapters/kms` skeleton, the dependency script
- Depends on: phase 0 committed.
- Verify:
  - `cargo test -p rustdrive-application` runs create-folder against fakes (1.2)
  - `rustdrive migrate` applies cleanly in CI
  - domain invariant unit tests
  - `/v1/*` stubs return 501 problem+json
  - the OpenAPI generation test passes
  - clippy `-D warnings` and the dependency-direction script pass
- Risks: this stream is the bottleneck. Port signatures that are wrong will ripple into every later stream, so review them before merge. Keep the scope to contracts.

**W1-CRYPTO: segmented AEAD and key derivation**
- Tasks: 2.1, 2.2, 2.3.
- Owns `crates/crypto/**`, `docs/encryption.md` (included through `#![doc = include_str!]` for the doctest).
- Depends on nothing (pure crate).
- Verify:
  - round-trip, truncation, extension, swap and bit-flip tests plus a proptest
  - known-answer tests for HKDF, HMAC and wrap
  - zeroize-on-drop test
  - a random-access segment decrypt API (`decrypt_segment(i)`, `ciphertext_range_for(plain_range)`) that download needs
- Risks: STREAM state has to be resumable across tus chunks and nodes. Expose a serializable encryptor state (nonce prefix, counter, DEK reference). See ambiguity #11.

**W1-WEB: web scaffold and shell parts that need no API**
- Tasks: 12.1, 12.3, 12.5 (12.4 if `deploy/` exists).
- Owns `web/**` except `web/src/lib/api/generated`, plus `.github/workflows/web.yml`.
- Depends on nothing.
- Verify:
  - `npm run check` and `npm test`
  - AuthService view-model tests with a fake Pyloros
  - error presenter tests for 4xx and 503
- Risks: the Node/Playwright toolchain in CI, and Pyloros PKCE client registration (external).

**W1-OPS: phase-0 gaps** (only if phase 0 is not finished separately)
- Tasks: phase-0 4.1, 4.3, 4.4, 5.1, 1.4 (compose with Vault and Pyloros, `setup.sh` registering the Rustdrive API audience, scopes, PKCE public client and introspection client, `ci.yml`, `README.md`).
- Owns `deploy/**`, `.github/workflows/ci.yml`, `README.md`.
- Verify: the stack is healthy and CI is green.
- Risks: this is external-service work (Pyloros image and config).

### Wave 2: adapters and cross-cutting infrastructure (8 streams, parallel)

| Stream | Tasks | Owns exclusively | May append to | Depends on | Verify | Risks |
|---|---|---|---|---|---|---|
| **W2-AUTH** | 4.1, 4.2, 4.5 | `adapters/auth-pyloros/src/{jwks,verify,introspect,claims}.rs`; `application/src/auth/roles.rs` (role → permission table); `http/src/auth/**` (extractor logic, scope checks, tenant header) | `wiring/auth.rs` | W1-CORE | JWKS fixture tests (valid, expired, wrong audience, bad signature, rotated key); role × endpoint table; primary/second/non-member org; absent claims give 503 + `Retry-After` | Introspection needs Pyloros client credentials; precedence between the static table and `org_permissions` (#8) |
| **W2-TENANCY** | 3.2, 3.3, 4.3, 4.4 | `postgres/src/{tenants,drives,authz}.rs`; `usecases/{tenancy,drives}.rs`; `routes/drives.rs`; `docs/authz.md` | migrations 0130–0139; `README.md` link line | W1-CORE (Kms fake) | 10 concurrent first requests create 1 tenant and 1 personal drive; 403 on shared-drive create; cross-user and cross-tenant return 404 and write an audit event | Guest gets no personal drive (#20); which tenant a cross-tenant denial is audited under (#9) |
| **W2-KMS** | 3.1 | `crates/adapters/kms/**` | `wiring/kms.rs` | W1-CORE, W1-OPS (Vault) | Shared suite on `local-file` and compose Vault: wrap, unwrap, Ed25519 sign | Vault transit Ed25519 key type and dev-mode token; flaky CI without Vault |
| **W2-JOBS** | 9.1, 9.2 | `postgres/src/{jobs,singleton}.rs`; `application/src/jobs/**` (handler registry); `bin/.../runtime.rs` worker loop; `routes/admin_jobs.rs` | migrations 0110–0119; `wiring/jobs.rs` | W1-CORE | SKIP LOCKED race; lease expiry; limit of 2 per kind with 4 workers; two worker processes run each singleton once | Per-kind concurrency across nodes needs a counting query or advisory locks |
| **W2-CONV** | 5.1 (without the create-folder API test) | `http/src/conventions/{page_token,fields,etag,idempotency}.rs`; `postgres/src/idempotency.rs` | migrations 0120–0129 | W1-CORE | Unit tests for each convention; middleware test with a dummy route; tampered token gives 400 | `fields=` filtering on typed DTOs, and how ETags interact with streamed bodies |
| **W2-CONTENT** | Pipeline part of 7.1 and 7.5 (not in tasks.md; shared by upload, download, copy, versions, keys) | `application/src/content/**` (encrypt-to-staging, decrypt-range, DEK wrap/unwrap through Kms and the tenant KEK cache, object-key derivation); `postgres/src/blobs.rs` (`BlobRepo`: upsert by locator, refcount ±, mark destroyed, batch DEKs for rotation) | migrations 0140–0149 | W1-CORE, W1-CRYPTO | Stored bytes are ciphertext; range-to-segment math covers suffix, cross-segment and 416; refcount tests | Bounded memory; KEK cache invalidation on rotation |
| **W2-AUDIT** | 11.1–11.4 | `postgres/src/audit.rs`; `application/src/audit/**`; `routes/admin_audit.rs`; `bin/.../admin/audit.rs`; `docs/audit.md` | migrations 0100–0109 (DB roles and grants); `wiring/audit.rs` | W1-CORE (`SingletonLock` and Kms fakes; the real ones come from W2-JOBS and W2-KMS after merge) | Contiguous sequence under concurrency; UPDATE/DELETE by the API role fails; signature check; tamper test fails at the edited seq; 403 without `drive.admin.audit` | Needs a second DB credential and role (#7); the "same transaction" wording (#6) |
| **W2-CLIENT** | 5.2, 5.3 | `crates/client/**`; `.github/workflows/openapi.yml`; `web/src/lib/api/generated` plus 12.2 | — | W1-CORE (stub OpenAPI) | CI fails on a stale document; a removed field breaks the web build; the client compiles against the stubs | Rust generators such as progenitor only read **OpenAPI 3.0**, while utoipa 5 emits **3.1** (#13) |

W1-WEB can continue with 12.4 here once `deploy/` exists.

### Wave 3: features (7 streams, parallel; each owns its handler bodies)

| Stream | Tasks | Owns exclusively | May append to | Depends on | Verify | Risks |
|---|---|---|---|---|---|---|
| **W3-TREE** | 6.1–6.5, plus the 5.1 "retried create makes one folder" test | `usecases/tree/**` (including `ensure_path` with the depth check); `postgres/src/{nodes,stars}.rs`; `routes/{files_create,files,trash}.rs`; trash purge job handler | migrations 0200–0219 | W2-* (authz, conv, jobs, blobs) | 409 `name_conflict` and `cycle`; 422 depth for create, move and copy; copying a 2 GB file makes zero BlobStore writes; rollback leaves no event; purge with a fake clock; non-organizer gets 403 | Subtree height queries (ltree); restore when the original parent is gone (#24) |
| **W3-UPLOAD** | 7.1–7.4, upload half of 7.6 | `usecases/upload/**`; `postgres/src/{uploads,versions_write}.rs`; `routes/{files_upload,uploads}.rs`; upload expiry job | migrations 0220–0239 | W2-CONTENT, W2-TENANCY, W2-JOBS; W3-TREE `TreeRepo` (fake until merge) | Byte-identical round trip; tus offset mismatch gives 409; foreign user gets 404; resume on a second node; dedup refcount 2; confidential folder gets no dedup; member flag change gets 403; expiry with a fake clock | Highest technical risk (#11); depends on tree impl only at integration |
| **W3-DOWNLOAD** | 7.5, download half of 7.6 | `usecases/download/**`; `routes/content.rs`; HTTP range parser | — | W2-CONTENT | Suffix range, 416, cross-segment; corrupted segment aborts the stream; `If-Range` with an old ETag gives 200; shredded blob gives 410 | Ending a chunked response mid-stream; bounded memory |
| **W3-VERSIONS** | 8.1 | `usecases/versions/**`; `postgres/src/versions_read.rs` (`VersionHistory`); `routes/versions.rs` | migrations 0240–0249 | W2-CONTENT (refcount), W2-TENANCY | Deleting the current version gives 409; no access gives 404; restore creates a new version and a `version.created` event | Seeds versions through the repo until W3-UPLOAD merges |
| **W3-FEED** | 9.3, 9.4 | `postgres/src/events_read.rs`; `usecases/changes/**`; `routes/changes.rs`; `docs/api/changes.md`; `scripts/smoke/changes.sh` | migrations 0250–0259 | W2-TENANCY (authz), W2-CONV (signed cursors) | Commit order under concurrent writers (safe watermark); inaccessible-drive filter; expired cursor gives 410 | W1 must put the `xid8` column on `events` (#18) |
| **W3-KEYS** | 10.1, 10.2 | `usecases/keys/**`; `routes/admin_keys.rs`; `bin/.../admin/keys.rs`; rotation job handler | migrations 0260–0269 | W2-KMS, W2-JOBS, W2-CONTENT, W2-AUDIT | Reads succeed after rotation; resume after a killed job; shred gives 410 `content_destroyed`; non-admin gets 403 plus an audit entry | KEK version history is not in the table list (#22) |
| **W3-WEB** | 13.1, 13.2, 13.4, 13.5, view-model part of 13.3 | `web/src/lib/{models,viewmodels,views}/drive*`, `upload*`, `versions*` | — | W2-CLIENT (generated types) | View-model tests with fake services; conflict component test | tus-js-client chunk size must be at least 5 MiB (#11) |

### Wave 4: integration and exit gate (1–2 streams)

- **W4-E2E**
  - Tasks: 7.7, 13.3 (Playwright reload-resume), 13.6, 14.1–14.4. Also the design's "every endpoint as tenant B against tenant A's IDs" sweep, and switching the integration tests over to the `client` crate.
  - Owns: `.github/workflows/nightly.yml`, `scripts/smoke/files.sh`, `docs/api/files.md`, `web/README.md`, `web/tests/e2e/**`, `crates/bin/rustdrive/tests/e2e_*`.
  - Verify: 5 GB upload with a node restart (nightly), tamper and crypto-shred tests in CI, the Playwright flows, clippy, the cognitive-complexity check, `openspec validate --all --strict`.
  - Risks: CI disk and time for 5 GB; Pyloros login automation in Playwright; no cognitive-complexity CI tool exists yet.

Critical path: W1-CORE → W2-CONTENT → W3-UPLOAD → W4-E2E. Peak parallelism is about 8 agents in wave 2 and 7 in wave 3.

## 3. Tasks that need external services or a decision

| Item | Tasks | What is needed |
|---|---|---|
| Pyloros | 4.1 integration, 12.3, 14.3 | Compose image plus `setup.sh` (missing), with: API audience and scopes `rustdrive:{read,write,admin}`; an introspection client and secret; a PKCE public client with redirect URIs; seeded admin, member and guest users in two orgs (for the 4.5 tests); a Playwright login path |
| Vault | 3.1, 11.2, 10.x | Compose Vault dev, transit engine, an Ed25519 signing key, and a choice of master-key wrap (transit encrypt/decrypt of the KEK bytes) |
| Web | 12.x, 13.x, 14.3 | Node version pin, Playwright browsers in CI, choice of static server for the CSP (nginx or Caddy in `deploy/`), oauth4webapi, tus-js-client |
| Metrics | 7.6 | Phase 0 has no metrics endpoint. Decide the crate (`metrics` plus the Prometheus exporter), the path or port, and which role serves it |
| OpenAPI to Rust client | 5.3 | Choose one: downgrade to 3.0 for generation, use a 3.1-capable generator, or write the client by hand on the shared DTOs |
| Resumable SHA-256 | 7.2 | Needs a hasher with serializable state (RustCrypto `digest` `SerializableState` or equivalent) |
| 5 GB test | 14.1 | Runner disk and time budget; nightly job |

## 4. Ambiguities and conflicts with phase 0 as built

1. Proposal "Impact" lists `domain`, `application`, `crypto`, `postgres`, `auth-pyloros`, `http` and `client` as new crates, but they already exist as skeletons. Only `adapters/kms` is new.
2. "`adapters/rustfs` gains multipart staging and copy": the `BlobStore` port and the RustFS adapter already have `copy`, `create/upload/complete/abort_multipart`. The only remaining piece is a staging key convention, so no rustfs stream is needed.
3. **1.3 "applies and reverts cleanly"**: phase 0 uses sqlx simple (irreversible) migrations and has no revert command. Either add `.down.sql` files and `migrate --revert`, or drop the revert requirement.
4. **`application` → `crypto` is forbidden** by the dependency-direction script. This needs a decision (section 1).
5. **`POST /v1/files` does two things** (folder/shortcut and simple upload). Solved by the dispatcher in section 1, but it needs to be written down.
6. **Audit timing contradicts itself.** file-upload "Atomic commit" says the audit entry is written in the same transaction. The design says a singleton writer tails events and appends to the chain. Proposed resolution: the transaction writes an audit-flagged event, and the chain entry follows asynchronously. The spec wording should change.
7. **Audit DB roles.** The spec says the API role may INSERT into `audit_log`, but if only the singleton writer appends, the API role needs no INSERT at all. Separate roles also need a second DB credential, and phase 0 config has one `database.url`.
8. **Where permissions come from.** The design says a static role → permission table. The spec and 4.5 say read `org_permissions`. Decide the precedence (union, or claim overrides table) and the exact permission names (`drive.create_shared`, `drive.admin.audit`, ...).
9. **Auditing denials.**
   - Denials are not state changes, so "one event per state change" and "audit derived from events" do not cover them. Decide whether a `authz.denied` event kind exists and whether it is excluded from the change feed.
   - A cross-tenant denial: which tenant's chain records it?
10. **6.5 "upload by path" and "S3-style path creation"**: phase 1 has no path-based endpoint, and S3 arrives in 4a. Proposal: implement `ensure_path` in application and test it there only.
11. **The tus, encryption and hash pipeline is underspecified.**
    - The 5 MiB S3 minimum part, 1 MiB AEAD segments and arbitrary tus chunk sizes do not fit together. Leftover plaintext between chunks would have to be persisted, and it can never be stored in plaintext.
    - `Tus-Max-Size` is the total-size limit, not a minimum chunk size.
    - The 64 MiB in-memory spool cannot span tus chunks on different nodes. In practice the convergent DEK path applies only to simple uploads (≤ 32 MiB), and every tus upload uses a random DEK with locator dedup.
    - Proposal: require tus chunks to be a multiple of 5 MiB except the last one, and say so explicitly.
12. **Locator vs object key**: whether these are distinct HMACs or the same value is implied but not stated.
13. **5.3** "generate client from OpenAPI": blocked by the 3.1 vs 3.0 tooling gap.
14. **7.6**: there is no metrics endpoint to append to.
15. **12.4 and 4.4** refer to `deploy/` and `README.md`, which do not exist.
16. **14.4**: no cognitive-complexity tool is set up in CI.
17. **Data model gaps against architecture.md.**
    - Stars are per user, but the architecture has a `starred_by[]` column. Recommend a `node_stars` table.
    - KEK versions and rotation progress (`tenant_keks`, `key_rotations`) are not in 1.3's table list.
    - `events` needs an `xid8` column for the safe watermark.
    - W1 must add all of these.
18. **Guests and personal drives.** tenancy says the first request "SHALL create a personal drive", while authentication says "guests SHALL have no personal drive". Proposal: skip provisioning for guests.
19. **Restore when the original parent is itself trashed or deleted**: not specified.
20. **Idempotency storage**: only JSON create responses should be stored. Streamed or upload POSTs need an explicit exclusion.
21. **4.3 versus confidential-flag and permanent-delete 403s.** The rule that needs to be written down: a caller who cannot read the node gets 404; a caller who can read it but lacks manage access gets 403.

## 5. Handoffs between streams

1. **Route permissions (from W2-AUTH).** The extractor enforces a permission when the handler names one (`RequireScope<Scope, Permission>`, markers in `http/src/auth/permissions.rs`), and records the denial as `authz.denied`. The stub handlers name only the scope, so no permission is enforced yet. Each route owner switches its handlers and then removes the `#[ignore]` from `permission_denials_by_endpoint_table` in `http/tests/auth.rs` (the last one to switch enables it):
   - W2-TENANCY, `routes/drives.rs`: `POST /v1/drives` takes `RequireScope<Write, CreateSharedDrive>`.
   - W2-AUDIT, `routes/admin_audit.rs`: all three handlers take `RequireScope<Admin, AdminAudit>`.
   - W3-KEYS, `routes/admin_keys.rs`: all three handlers take `RequireScope<Admin, AdminKeys>`.
   - W2-JOBS, `routes/admin_jobs.rs`: both handlers take `RequireScope<Admin, AdminJobs>`.
