# Design: Phase 1 — Core drive

## Context

Phase 0 delivers the Cargo workspace, CI, the compose stack (Postgres, RustFS ×4, Pyloros, Vault dev), the role-based binary and a `BlobStore` port whose conformance suite passes on RustFS and MinIO. Pyloros is set up by script, but its ReBAC model is not installed until phase 2. Everything here follows [docs/architecture.md](../../../docs/architecture.md).

## Goals / Non-Goals

**Goals:**
- A usable multi-tenant drive over REST and the web app: tree, uploads, downloads, versions, trash.
- Encryption, the transactional event log and the audit chain built into every write path from the first commit.
- Stateless API and worker roles: any node accepts any request, including the next upload chunk.

**Non-Goals:**
- ReBAC and sharing (phase 2). Phase-1 authorization is an interim rule inside `AuthzPort` (see Decisions).
- Hooks, virus scanning, SSE, webhooks, other interfaces, decentralized storage (later phases; see proposal).
- Blob deletion. Refcounts are kept exact, but GC lands in phase 7.

## Decisions

### Layout and ports (D1, D4)
Use cases live in `application` and depend only on ports:

| Port | Phase-1 adapter | Notes |
| --- | --- | --- |
| `BlobStore` | `adapters/rustfs` (S3 API) | Adds multipart staging, server-side copy, delete-staging |
| `Kms` | `adapters/kms`: `vault-transit`, `local-file` (dev/test) | `aws-kms` deferred until an AWS deploy needs it |
| `MetadataRepo` (tree, versions, blobs, drives) | `adapters/postgres` | sqlx, compile-time checked queries. Split into one narrow port per file (`TreeRepo`, `VersionWriter`, `VersionHistory`, `BlobRepo`, `DriveRepo`, `TenantRepo`, `UploadRepo`, `StarRepo`, `IdempotencyStore`), all reached through one `UnitOfWork` transaction; see Wave-1 decisions |
| `AuthPort` | `adapters/auth-pyloros` | JWKS verify + introspection fallback |
| `AuthzPort` | `adapters/postgres` (interim drive-membership rule) | Replaced by the Pyloros ReBAC adapter in phase 2; use cases already call `check(subject, permission, node)` |
| `JobQueue` | `adapters/postgres` | `SKIP LOCKED`, leases |
| `EventBus` | `adapters/postgres` (events table + `LISTEN/NOTIFY` wake-up) | NATS optional later (D6) |
| `AuditLog` | `adapters/postgres` | Chain writer + checkpoints |
| `Clock`, `IdGen` | in-process | Deterministic fakes in tests |

`interfaces/http` (axum, utoipa) is the only interface this phase. The wire types live in the pure crate `api-types`; `client` is written by hand on those types (A9) and reused by integration tests now and CLI/TUI later.

### Interim authorization (D5)
`AuthzPort::check` answers from Postgres: personal drive owner ⇒ manage; shared-drive organizer ⇒ manage; shared-drive member ⇒ write (`drive_members` table). Product permissions come from the role claim via a static role → permission table. Use cases never read drive membership directly, so the phase 2 swap to Pyloros ReBAC changes only the adapter. `drive_members` becomes the source for seeding drive relations in phase 2.

### Tenancy
Tenant = Pyloros organization (resolved question). Tenants are created lazily on first authenticated request: the KEK is generated and wrapped by the KMS master key, and a 256-bit convergence secret and object-key secret are generated and stored KMS-wrapped. Every table carries `tenant_id`, and every repository method takes a `TenantId`. An integration test runs every endpoint as tenant B against tenant A's IDs.

### Encryption (D3, D8)
- `crypto` crate: STREAM construction over XChaCha20-Poly1305 by default (AES-256-GCM selectable), 1 MiB segments, header `{magic, format_version, cipher, key_version, segment_size, nonce_prefix}`. Nonce = prefix ‖ u32 counter ‖ last-flag.
- DEK: HKDF-SHA256(convergence secret, sha256(plaintext)) by default; random for confidential folders. DEK wrapped with the tenant KEK (AEAD), KEK wrapped by the KMS.
- Object key: `t/{tenant_short}/{hex(HMAC-SHA256(object_secret, sha256))}`; random object key for confidential blobs.
- The convergent DEK needs the plaintext hash before encryption, so only simple uploads (at most 32 MiB, hashed in memory first) use it. Resumable (tus) uploads are encrypted with a random DEK into staging while hashing, because their chunks may arrive on different nodes (A7). On commit, if the tenant locator exists, staging is dropped (dedup). Otherwise the staged blob is kept as is, with its random DEK wrapped. Dedup still works because the locator, not the DEK, identifies content. So large files keep dedup without a second pass, and confidential handling stays simple.
- Locator and object key are distinct HMACs of the plaintext hash under distinct tenant secrets (A8).
- Rotation: a resumable job re-wraps `wrapped_dek` batch by batch and records progress. Shredding overwrites `wrapped_dek` (or destroys the KEK in KMS) and marks the blob `destroyed`.

### Upload pipeline
tus state (`uploads` table: offset, staging key, multipart upload ID, part ETags, encryptor and hash state sealed under the tenant KEK, never under the upload's DEK, whose nonce space belongs to the blob's segments) is durable. Incremental SHA-256 state is serialized after each part, so another node can continue the hash. Every chunk but the last must be a multiple of 5 MiB, the S3 minimum part size, so no plaintext is ever carried between chunks; `OPTIONS` advertises the multiple in `Rustdrive-Chunk-Multiple` (A7). Commit runs one transaction: blob upsert (refcount), version, node, event (flagged `audited` when the action is audited), follow-up jobs. The pre-commit step is a `HookRunner` port with a no-op adapter.

### Events, feed and audit (D9)
`events.seq` is a BIGSERIAL, but commit order can differ from seq order under concurrency. The feed therefore reads only up to a safe watermark: the highest seq below which no writer is still in flight. A snapshot's `xmin` cannot give it (in-flight rows are invisible, and their xids are not ordered like their seqs), so each event writer holds a shared transaction-scoped advisory lock from just before it draws its seq until it ends; the reader takes the sequence's last value, then waits for the lock holders of that moment (`migrations/0250_events_feed.sql`). The `xid` column stays for diagnostics. Cursors are opaque, signed `{tenant, seq}` values. The audit writer is a singleton (advisory lock per tenant shard) that tails events flagged `audited` and appends chain entries asynchronously (A3). Canonical JSON is RFC 8785 (JCS). Checkpoints are signed through `Kms::sign` with Ed25519 (Vault Transit supports Ed25519 keys). Only the writer's DB role (`database.audit_url`) may insert into `audit_log`, and no role may update or delete; the API role reads.

### API conventions
Page tokens are HMAC-signed. Idempotency keys are stored in `idempotency_keys(tenant, actor, key, request_hash, response, expires_at)`. Errors use a single `ApiError` → problem+json mapper. The OpenAPI document is committed in `openapi/rustdrive.json` and diffed in CI.

### Web (D11)
`web/` with SvelteKit 2, Svelte 5 runes, adapter-static, openapi-typescript + openapi-fetch, tus-js-client (with its URL storage pointing at an in-memory + sessionStorage fingerprint store holding no tokens). `AuthService` uses oauth4webapi for PKCE. The CSP is set by the static file server config in `deploy/`.

### Wave-1 decisions (A1–A15)

Decided 2026-12-04 before the parallel work streams started (`streams.md` section 0); every stream treats them as fixed.

| # | Decision |
| --- | --- |
| A1 | `application → crypto` is allowed: crypto is a pure crate with no I/O. `scripts/check_dependency_direction.py` allows it. |
| A2 | Migrations stay forward-only (sqlx simple migrations). Task 1.3 verifies that they apply cleanly and that a second run applies nothing; there is no revert. |
| A3 | The commit transaction writes an event flagged `audited`; a singleton audit writer appends the hash-chain entry asynchronously. Only the writer's DB role may insert into `audit_log`; it connects with `database.audit_url` (defaults to `database.url` in development). |
| A4 | Effective permissions = static role → permission table ∪ the `org_permissions` claim. Names: `drive.create_shared`, `drive.admin.audit`, `drive.admin.keys`, `drive.admin.jobs`. |
| A5 | Denials write an `authz.denied` event in the caller's resolved tenant: audited, and excluded from the change feed. |
| A6 | `ensure_path` lives in `application` and is tested there only; phase 1 has no path-based endpoint. |
| A7 | tus chunks must be a multiple of 5 MiB except the last (400 otherwise, advertised in `OPTIONS`). tus uploads use a random DEK and dedup by locator at commit; convergent DEKs apply to simple uploads only. |
| A8 | Locator and object key are distinct HMACs under distinct tenant secrets. |
| A9 | Wire types live in the pure crate `crates/api-types` (serde + utoipa), used by `http` and `client`. The client is hand-written on those types; `openapi/rustdrive.json` (OpenAPI 3.1) is generated and diff-checked. |
| A10 | Metrics: `metrics` + `metrics-exporter-prometheus`, served at `/metrics` on `observability.metrics_addr` (default `127.0.0.1:9464`) by every role. |
| A11 | The schema adds `node_stars`, `tenant_keks`, `key_rotations`, and an `xid8` column on `events` (default `pg_current_xact_id()`) for the feed's safe watermark. |
| A12 | Guests get no personal drive. |
| A13 | Restoring a node whose parent is gone or trashed restores it to the drive root (with the conflict suffix). |
| A14 | `Idempotency-Key` stores only JSON create responses (at most 64 KiB); upload and streaming POSTs ignore the header. |
| A15 | A caller who cannot read a node gets 404; one who can read it but lacks the needed permission gets 403. |

How wave 1 lands these contracts:

- **Ports and transactions.** One narrow trait per file under `application/src/ports/`. Transactional repositories are reached only through `UnitOfWork::begin() → Tx` (`tx.tree()`, `tx.events()`, `tx.jobs()`, ...), so an upload commit (blob, version, node, event, jobs) is one transaction. `PgTx` implements every repository, one `impl` block per file in `adapters/postgres`; dropping a `Tx` rolls it back. Services (`AuthzPort`, `AuditLog`, `BlobStore`, `Kms`, `SingletonLock`, `HookRunner`, `Clock`, `IdGen`) are shared objects outside any transaction. In-memory fakes of every port live in `application::fakes` (feature `fakes`).
- **Errors.** `AppError` carries a stable code; `interfaces/http/src/error.rs` is the only mapper to problem+json, which now has a `code` field.
- **HTTP.** Every phase-1 endpoint is registered contract-first through utoipa-axum's `OpenApiRouter` (one file per area) and answers 501 `not_implemented` until its stream lands. Routes declare their scope with a typed extractor, `RequireScope<Read|Write|Admin>`. `POST /v1/files` dispatches on `uploadType=media` (simple upload) versus a JSON body (create folder or shortcut).
- **Schema.** Every tenant-scoped table carries `tenant_id` and keys on `(tenant_id, id)`, so foreign keys cannot cross tenants. Live sibling names are unique through a partial index; drive roots and current versions use deferrable foreign keys so they are inserted in the same transaction as their owner.

## Risks / Trade-offs

| Risk (register) | Mitigation in this phase |
| --- | --- |
| RustFS maturity (0–1) | Only S3 calls through `BlobStore`; the phase-0 conformance suite extended to multipart staging and copy, run against RustFS and MinIO in CI |
| Accidental public or permanent publication (1) | No plaintext path to storage exists; encryption cannot be disabled; there is no publish feature yet |
| GDPR erasure vs. permanence (1) | Crypto-shredding of DEK and KEK implemented and tested now, before any permanent copies exist |
| Large files through API nodes (1) | Backpressured streaming in both directions, segment-aligned Range, per-node bytes/s metrics; memory bound asserted in a 5 GB test |
| Convergent encryption reveals "same file" (1) | Dedup scoped per tenant; HMAC'd object keys; confidential folders use random DEKs and random object keys |
| Audit chain contention or forks (1) | Single elected writer per tenant, INSERT-only API role, tamper test in CI |
| Token theft from the browser (1) | Token in memory only, refresh-token rotation, strict CSP, app domain only |

Trade-offs: the large-file path uses a random DEK even for convergent content, so two tenants' large blobs and small blobs differ in key derivation; both are still per-tenant only. The safe-watermark feed adds up to one transaction's latency to change visibility.

## Resolved Questions

Decided 2026-12-03 (recorded in `docs/architecture.md` → Decision log):

- **Default cipher:** XChaCha20-Poly1305 is the default (no AES-NI dependency, 192-bit nonces). A tenant can select AES-256-GCM for FIPS-aligned deployments; the header names the cipher, so both decrypt side by side.
- **Organization and roles source (verified in Pyloros `src/access_tokens.rs` at 7b0b5ff):** access tokens carry `org` (primary org), `orgs` (active memberships), `roles`, `org_roles`, `permissions`, `org_permissions` and `entitlements`. `AuthPort` reads them from the token; no userinfo call. Pyloros omits role claims when its IAM lookup fails, and userinfo returns null in the same case, so absent role claims fail closed with 503 and a refresh hint. Users in several orgs pick a tenant with `X-Rustdrive-Tenant`, checked against `orgs`.
- **Nesting limit:** Pyloros checks stop at 16 hops (`MAX_DEPTH`, `src/profile/rebac/check.rs`). Group or org access to a drive needs the folder chain plus two hops, so the tree is capped at 14 folder levels from phase 1 on, before deep trees exist.
- **Large uploads:** uploads above the 64 MiB spool threshold use a random DEK and dedup by tenant locator, as described under Encryption above.
