# Tasks: Phase 1 — Core drive

## 1. Domain and application skeleton

- [x] 1.1 Create `domain` crate with tenant, drive, node, version, blob and event types and invariants (unique sibling names, no cycles); verify with unit tests for each invariant
- [x] 1.2 Create `application` crate with ports (`BlobStore`, `Kms`, `MetadataRepo`, `AuthPort`, `AuthzPort`, `JobQueue`, `EventBus`, `AuditLog`, `HookRunner`, `Clock`, `IdGen`) and in-memory fakes; verify `cargo test -p application` runs a create-folder use case against fakes
- [x] 1.3 Add migrations for tenants, drives, drive_members, nodes, versions, blobs, uploads, events, jobs, idempotency_keys, audit_log, audit_checkpoints with tenant_id everywhere; verify `rustdrive migrate` applies cleanly in CI and a second run applies nothing

## 2. Crypto

- [x] 2.1 Implement the segmented AEAD format (header, STREAM nonces, 1 MiB segments, XChaCha20-Poly1305 default and AES-256-GCM per-tenant option) with streaming encrypt/decrypt and random-access segment decrypt; verify round-trip, truncation, extension, swap and bit-flip tests plus a proptest
- [x] 2.2 Implement DEK derivation (convergent and random), DEK wrapping under KEK, object-key HMAC, and zeroization; verify known-answer tests and that keys are zeroized on drop
- [x] 2.3 Document the blob format and key hierarchy in `docs/encryption.md`; verify the doc's example header decodes in a doctest

## 3. KMS and tenancy

- [ ] 3.1 Implement `Kms` adapters `vault-transit` (wrap, unwrap, sign Ed25519) and `local-file`; verify the shared adapter test suite passes on both against compose Vault
- [x] 3.2 Implement lazy tenant provisioning (KEK, convergence and object secrets) and personal-drive creation; verify an integration test that a new org's first request creates exactly one tenant and one personal drive, even under 10 concurrent first requests
- [x] 3.3 Implement shared drives and drive membership (create, list, add/remove members, organizers) gated on `drive.create_shared`; verify API tests for allowed and 403 cases

## 4. Authentication and interim authorization

- [x] 4.1 Implement `adapters/auth-pyloros` token verification with JWKS cache, unknown-kid refresh and introspection fallback; verify tests with a local JWKS fixture for valid, expired, wrong audience, bad signature and rotated key
- [x] 4.2 Implement scope checks and the role → permission table; verify a role × endpoint table test for admin, member and guest
- [x] 4.3 Implement the interim `AuthzPort` (owner, organizer, member) and audit of denials; verify cross-user and cross-tenant tests return 404 and write an audit entry
- [x] 4.4 Document the phase-1 access rule and its phase-2 replacement in `docs/authz.md`; verify the doc is linked from README
- [x] 4.5 Resolve the tenant from `org.id` or a validated `X-Rustdrive-Tenant` header (must be in `orgs`), and read roles and permissions from `org_roles`/`org_permissions` with the global `roles`/`permissions` fallback; verify tests for primary org, second org, non-member org (403), and absent role claims (503 with `Retry-After`)

## 5. HTTP API conventions

- [x] 5.1 Implement problem+json errors, signed page tokens, `fields=`, ETag/If-Match/If-None-Match middleware and Idempotency-Key storage; verify unit tests for each and an API test that a retried create makes one folder
- [x] 5.2 Generate OpenAPI with utoipa, commit `openapi/rustdrive.json` and add the CI diff check; verify CI fails on a deliberately stale document
- [x] 5.3 Generate the shared `client` crate from OpenAPI; verify integration tests use it

## 6. File tree

- [x] 6.1 Implement create folder/shortcut, get, list children (ordering, pagination), rename, move (cycle check, same drive), star; verify API tests incl. 409 name conflict and cycle
- [x] 6.2 Implement copy as blob reference + refcount increment, including folder subtrees; verify that copying a 2 GB file writes no bytes to blob storage (BlobStore call counter)
- [x] 6.3 Implement trash, restore (with suffix on conflict), permanent delete, empty trash, and the retention purge singleton; verify tests incl. 403 for non-organizer permanent delete and a purge test with a fake clock
- [x] 6.4 Emit one event per change for every tree operation; verify a test that rolls back a transaction and finds no event
- [x] 6.5 Enforce the configurable nesting limit (default 14) in the shared tree use cases for create, move, copy and path-based upload, using the subtree height for moves and copies; verify API tests for each 422 case and a test that S3-style path creation goes through the same check

## 7. Upload and download

- [x] 7.1 Implement simple upload (≤ 32 MiB, 413 above) through hash → encrypt → stage → commit; verify byte-for-byte round trip and that stored objects are ciphertext
- [x] 7.2 Implement tus create, PATCH, HEAD and DELETE with durable state, resumable hash state and multipart staging; verify offset-mismatch 409, foreign-user 404 and resume on a second node in an integration test
- [x] 7.3 Implement dedup by tenant locator and confidential-folder random keys (manage-only flag); verify same-content-two-folders refcount 2, cross-tenant separate blobs, confidential no-dedup and 403 on flag change by member
- [x] 7.4 Implement upload expiry singleton that aborts multipart uploads and deletes staging; verify with a fake clock
- [x] 7.5 Implement streamed download with segment-aligned Range, ETag, If-None-Match, If-Range and integrity abort; verify range edge cases (suffix, 416, cross-segment) and a corrupted-segment test
- [x] 7.6 Add per-node bytes/s metrics for upload and download; verify they appear on the metrics endpoint
- [ ] 7.7 Document upload and download in `docs/api/files.md` with curl examples; verify the examples run in the CI smoke script

## 8. Versions

- [x] 8.1 Implement version list, get, label, keep-forever, restore and delete (non-current, manage only); verify API tests incl. 409 on deleting current and 404 without access

## 9. Change feed and jobs

- [x] 9.1 Implement the Postgres job queue (enqueue in tx, SKIP LOCKED claim, leases, heartbeat, backoff, dead-letter, per-kind concurrency, admin requeue); verify race, lease-expiry and concurrency-limit tests
- [x] 9.2 Implement advisory-lock singletons; verify that with two worker processes each singleton runs on one
- [x] 9.3 Implement start-cursor and changes endpoints with safe watermark, drive filter, read-time authz and 410 on expired cursors; verify ordering under concurrent writers and the inaccessible-drive filter
- [ ] 9.4 Document the change feed in `docs/api/changes.md`; verify the doc's resume example in the smoke script

## 10. Keys: rotation and shredding

- [x] 10.1 Implement `rustdrive admin keys rotate` as a resumable re-wrap job; verify reads after rotation and resume after a killed job
- [x] 10.2 Implement DEK and KEK shredding (admin only, audited) with 410 `content_destroyed`; verify the crypto-shred test and the 403 + audit entry for non-admins

## 11. Audit log

- [x] 11.1 Implement the singleton chain writer (JCS canonical JSON, SHA-256 chain), INSERT-only API role and audited action set; verify contiguous seq under concurrent load and that UPDATE/DELETE by the API role fails
- [x] 11.2 Implement Ed25519 checkpoints via KMS; verify signature check in a test
- [x] 11.3 Implement `rustdrive admin audit verify [--from]`, the verify and list endpoints, and JSONL export; verify the tamper test fails at the edited seq and 403 without `drive.admin.audit`
- [x] 11.4 Document the audit log and verification in `docs/audit.md`; verify the documented command output matches the test fixture

## 12. Web app shell

- [x] 12.1 Scaffold `web/` (SvelteKit 2, Svelte 5, adapter-static, Vitest, Testing Library, Playwright, svelte-check) with the models/viewmodels/views/di layout; verify `npm run check` and `npm test` pass in CI
- [x] 12.2 Generate the API client from `openapi/rustdrive.json` in CI; verify a removed field breaks the web build
- [x] 12.3 Implement `AuthService` (PKCE, in-memory token, refresh rotation, sign-out) and the auth guard; verify view-model tests with a fake Pyloros and a Playwright check that web storage holds no tokens
- [x] 12.4 Configure strict CSP in the static server config; verify a Playwright test that a script-tag file name renders as text and CSP blocks inline script
- [x] 12.5 Implement the problem+json error presenter with retry; verify view-model tests for 4xx and 503

## 13. Web drive browser

- [x] 13.1 Implement `DriveBrowserVM` and views (drives, tree, breadcrumbs, list/grid, sort, paging, not-found); verify view-model unit tests with fake services
- [x] 13.2 Implement file operations incl. multi-select and trash view; verify view-model tests and component tests for conflict display
- [ ] 13.3 Implement `UploadService` (tus-js-client) and `UploadQueueVM` with pause/resume/cancel and reload resume; verify view-model tests and a Playwright reload-resume test
- [x] 13.4 Implement download and `VersionHistoryVM`; verify view-model tests
- [x] 13.5 Implement change-feed polling into open view models; verify a view-model test with a fake feed
- [ ] 13.6 Document the web architecture in `web/README.md`; verify it lists the commands CI runs

## 14. Exit gate

- [ ] 14.1 Run the 5 GB resumable upload test: upload through node 1, restart it mid-upload, finish through node 2, and compare SHA-256; verify it passes in CI (nightly job if too slow for PRs)
- [ ] 14.2 Run the audit tamper test and the crypto-shred test in CI; verify both pass
- [ ] 14.3 Run Playwright flows against the compose stack: sign in, create folder, upload, browse, rename, move, trash/restore, download, restore a version; verify all pass
- [ ] 14.4 Run `cargo clippy -D warnings`, `cargo test`, the cognitive-complexity check (≤ 15 backend, 8–12 frontend) and `openspec validate --all --strict`; verify all pass
