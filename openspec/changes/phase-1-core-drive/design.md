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
| `MetadataRepo` (tree, versions, blobs, drives) | `adapters/postgres` | sqlx, compile-time checked queries |
| `AuthPort` | `adapters/auth-pyloros` | JWKS verify + introspection fallback |
| `AuthzPort` | `adapters/postgres` (interim drive-membership rule) | Replaced by the Pyloros ReBAC adapter in phase 2; use cases already call `check(subject, permission, node)` |
| `JobQueue` | `adapters/postgres` | `SKIP LOCKED`, leases |
| `EventBus` | `adapters/postgres` (events table + `LISTEN/NOTIFY` wake-up) | NATS optional later (D6) |
| `AuditLog` | `adapters/postgres` | Chain writer + checkpoints |
| `Clock`, `IdGen` | in-process | Deterministic fakes in tests |

`interfaces/http` (axum, utoipa) is the only interface this phase. `client` is generated from the OpenAPI document and reused by integration tests now and CLI/TUI later.

### Interim authorization (D5)
`AuthzPort::check` answers from Postgres: personal drive owner ⇒ manage; shared-drive organizer ⇒ manage; shared-drive member ⇒ write (`drive_members` table). Product permissions come from the role claim via a static role → permission table. Use cases never read drive membership directly, so the phase 2 swap to Pyloros ReBAC changes only the adapter. `drive_members` becomes the source for seeding drive relations in phase 2.

### Tenancy
Tenant = Pyloros organization (resolved question). Tenants are created lazily on first authenticated request: the KEK is generated and wrapped by the KMS master key, and a 256-bit convergence secret and object-key secret are generated and stored KMS-wrapped. Every table carries `tenant_id`, and every repository method takes a `TenantId`. An integration test runs every endpoint as tenant B against tenant A's IDs.

### Encryption (D3, D8)
- `crypto` crate: STREAM construction over XChaCha20-Poly1305 by default (AES-256-GCM selectable), 1 MiB segments, header `{magic, format_version, cipher, key_version, segment_size, nonce_prefix}`. Nonce = prefix ‖ u32 counter ‖ last-flag.
- DEK: HKDF-SHA256(convergence secret, sha256(plaintext)) by default; random for confidential folders. DEK wrapped with the tenant KEK (AEAD), KEK wrapped by the KMS.
- Object key: `t/{tenant_short}/{hex(HMAC-SHA256(object_secret, sha256))}`; random object key for confidential blobs.
- The convergent DEK needs the plaintext hash before encryption. Uploads up to a spool threshold (64 MiB) are hashed in memory first. Larger uploads are encrypted with a random DEK into staging while hashing. On commit, if the tenant locator exists, staging is dropped (dedup). Otherwise the staged blob is kept as is, with its random DEK wrapped. Dedup still works because the locator, not the DEK, identifies content. So large files keep dedup without a second pass, and confidential handling stays simple.
- Rotation: a resumable job re-wraps `wrapped_dek` batch by batch and records progress. Shredding overwrites `wrapped_dek` (or destroys the KEK in KMS) and marks the blob `destroyed`.

### Upload pipeline
tus state (`uploads` table: offset, staging key, multipart upload ID, part ETags, hash state) is durable. Incremental SHA-256 state is serialized after each part, so another node can continue the hash. Parts are buffered to the 5 MiB S3 minimum part size per tus chunk; clients are told the minimum chunk size via `Tus-Max-Size`/documentation. Commit runs one transaction: blob upsert (refcount), version, node, event, audit (if auditable), follow-up jobs. The pre-commit step is a `HookRunner` port with a no-op adapter.

### Events, feed and audit (D9)
`events.seq` is a BIGSERIAL, but commit order can differ from seq order under concurrency. The feed therefore reads only up to a safe watermark: the lowest seq of any in-flight transaction (tracked via `pg_snapshot_xmin` with an xid column). Cursors are opaque, signed `{tenant, seq}` values. The audit writer is a singleton (advisory lock per tenant shard) that tails events and appends chain entries. Canonical JSON is RFC 8785 (JCS). Checkpoints are signed through `Kms::sign` with Ed25519 (Vault Transit supports Ed25519 keys). The API's DB role has `INSERT, SELECT` only on `audit_log`; the writer uses a separate role.

### API conventions
Page tokens are HMAC-signed. Idempotency keys are stored in `idempotency_keys(tenant, actor, key, request_hash, response, expires_at)`. Errors use a single `ApiError` → problem+json mapper. The OpenAPI document is committed in `openapi/rustdrive.json` and diffed in CI.

### Web (D11)
`web/` with SvelteKit 2, Svelte 5 runes, adapter-static, openapi-typescript + openapi-fetch, tus-js-client (with its URL storage pointing at an in-memory + sessionStorage fingerprint store holding no tokens). `AuthService` uses oauth4webapi for PKCE. The CSP is set by the static file server config in `deploy/`.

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
