# Proposal: Phase 1 — Core drive

Roadmap phase 1 of 7 (4–5 weeks). See [ROADMAP.md](../../../ROADMAP.md) and [docs/architecture.md](../../../docs/architecture.md).

## Why

Phase 0 gives us a running stack and a blob store, but no product. Phase 1 builds the drive itself: a multi-tenant file tree with resumable uploads, streamed downloads and versions. Encryption, the change feed and the tamper-evident audit log land now because retrofitting them onto stored data and existing write paths would be costly (D8, D9).

## What Changes

- Tenants map to Pyloros organizations; every row and blob is scoped to one tenant.
- The API verifies Pyloros access tokens locally (JWKS) and reads RBAC roles from claims.
- Personal and shared drives, folders, files and shortcuts, with rename, move, copy, star, trash, restore and permanent delete.
- Simple uploads (≤ 32 MiB) and tus 1.0 resumable uploads that resume on any node.
- Streamed downloads with segment-aligned Range support, ETags and conditional requests.
- Version history with restore, labels and keep-forever.
- Encryption on by default: segmented AEAD, a KMS → tenant KEK → DEK hierarchy, per-tenant convergent dedup, confidential folders with random DEKs, key rotation and crypto-shredding.
- One event row per state change, in the same transaction; a cursor-based change feed API.
- A Postgres job queue with leases, retries and a dead-letter state.
- A per-tenant hash-chained audit log, signed checkpoints and a verify command.
- REST conventions: cursor pagination, `fields=`, ETags + `If-Match`, `Idempotency-Key`, RFC 9457 errors, OpenAPI generated from code.
- Web app shell (SvelteKit, MVVM, PKCE login, strict CSP) and the drive browser, upload queue and version history screens.

## Non-goals

- Per-file sharing and ReBAC. In phase 1 a user can access a drive only as its owner (personal) or as a tenant member granted by drive membership stored in Rustdrive, with RBAC roles from token claims. ReBAC, sharing, share links and file requests arrive in phase 2.
- Metadata, annotations, comments, labels and search (phase 3).
- S3, WebDAV, MCP, CLI and TUI interfaces (phase 4).
- SSE watch, webhooks and WASM hooks (phase 5). The upload pipeline reserves the pre-commit step but runs no hooks.
- Virus scanning (phase 2, with file requests).
- IPFS, Arweave, audit anchoring and site publishing (phase 6).
- Multi-node leader election hardening, blob GC deletion, load tests and Helm (phase 7). Phase 1 records refcounts but never deletes blobs.
- Zip archive downloads (`POST /v1/files/archive`): deferred to a later change.

## Capabilities

### New Capabilities

- `tenancy`: tenants as Pyloros organizations, tenant isolation of data and keys, drives per tenant.
- `authentication`: bearer token verification, tenant and role resolution, RBAC role checks for phase 1.
- `api-conventions`: pagination, partial responses, ETags, idempotency, problem+json errors, published OpenAPI.
- `file-tree`: drives, folders, files, shortcuts; rename, move, copy, star, trash, restore, delete.
- `file-upload`: simple and resumable uploads, hashing, dedup, atomic commit.
- `file-download`: streamed, decrypted downloads with Range and conditional requests.
- `file-versions`: version history, restore, labels, keep-forever.
- `blob-encryption`: encryption at rest by default, key hierarchy, confidential folders, rotation, crypto-shredding.
- `change-feed`: transactional event log and cursor-based change API.
- `background-jobs`: durable job queue with leases, retries and dead-lettering.
- `audit-log`: tamper-evident per-tenant audit chain, signed checkpoints, verification.
- `web-app-shell`: SvelteKit SPA shell, sign-in, token handling, CSP, MVVM structure.
- `web-drive-browser`: drive browser, upload queue and version history screens.

### Modified Capabilities

None. Phase 0 capabilities (`service-runtime`, `blob-store`, `dev-environment`) are used, not changed.

## Impact

- New crates: `domain`, `application`, `crypto`, `adapters/postgres`, `adapters/kms`, `adapters/auth-pyloros` (token verification only), `interfaces/http`, `client`.
- `adapters/rustfs` gains multipart staging and copy for the upload pipeline.
- New migrations for `tenants`, `drives`, `drive_members`, `nodes`, `versions`, `blobs`, `events`, `jobs`, `audit_log`, `audit_checkpoints`, `idempotency_keys`, `uploads`.
- New public REST API under `/v1` (files, uploads, versions, trash, drives, changes, admin audit).
- New `web/` SvelteKit app.
- Compose stack gains Vault dev for the KMS adapter.
