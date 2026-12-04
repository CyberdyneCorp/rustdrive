# Tasks

## 1. Pyloros model and setup

- [ ] 1.1 Contract test on the pinned Pyloros image: the D-2.2 model installs; organizer → drive → folder → file yields `manage` on the file; a file at the 14-level nesting cap is readable through a drive group (16 hops) and through org membership (15 hops) with a 200 decision, and one level deeper answers 503, never a denial; a variant model with `drive` missing `write` is rejected with 422; verify the test runs in the Pyloros contract job
- [x] 1.2 Add `deploy/pyloros/rebac-model.json` and the idempotent model install step plus `--check` mode to the setup script; verify that running it twice on a fresh compose stack changes nothing the second time and that `--check` fails after a manual model edit
- [x] 1.3 Extend the role catalog with the product permissions per role; verify with `cyberauth` role listing in the setup script's smoke test
- [ ] 1.4 Document the setup and model-change procedure in `docs/pyloros.md`; verify the documented commands run as written against compose

## 2. AuthzPort and Pyloros adapter

- [x] 2.1 Define `AuthzPort`, `Permission`, `Subject`, `ObjectRef` and `Decision` in `application`; verify with `cargo check` and doc-tests
- [x] 2.2 Implement the in-memory fake that evaluates the model locally; verify with unit tests for inheritance, the permission order and sibling isolation
- [ ] 2.3 Implement the Pyloros adapter (`check`, `check_bulk`, `lookup_resources`, `write`) against `openapi/rebac.yaml`; verify with contract tests against the pinned Pyloros image in CI
- [x] 2.4 Run the same contract suite against the fake; verify both adapters pass the identical test list
- [ ] 2.5 Add the decision cache (TTL 5 s, local invalidation on write, cross-node invalidation from `permission.*`/`file.moved` events via the phase-1 `EventBus` LISTEN/NOTIFY wake-up) and fail-closed error mapping to 503; verify with tests for revoke-on-same-node, revoke-on-another-node (two API processes, denied within 2 s) and Pyloros-timeout scenarios
  - Still open for 2.5 (component-level tests in `crates/bin/rustdrive/tests/decision_cache.rs` run both nodes in one process over the fake graph): revoke-on-another-node with two `rustdrive serve` processes once the cache is in the request path (W2-AUTHZ, `wiring::authz::decision_cache`); the same test over the Pyloros `RebacPort`, gated on `PYLOROS_READ_TOKEN` like `.github/workflows/pyloros.yml` (W2-REBAC); an adapter-level test that a Pyloros call exceeding `request_timeout_ms` answers `Unavailable` and 503 (W2-REBAC); relay and compensation deliveries invalidating other nodes (W2-OUTBOX, design D-2.4 rule 4)
- [x] 2.6 Reject cross-tenant subjects in the domain before any port call; verify with a unit test that the port is never invoked

## 3. Enforce authorization in phase-1 use cases

- [ ] 3.1 Replace the owner-only check with `AuthzPort` in get, download, version reads, update, move, copy, trash, restore and permanent delete, with the permission table from the access-control spec; verify with the role × endpoint authz matrix test (all roles × all phase 1–2 endpoints, including 404 for unreadable nodes)
- [ ] 3.2 Filter folder listings with `check_bulk` per page plus the parent-readable shortcut, with a stable cursor; verify with the mixed-permission folder test and a pagination test where denied children span page boundaries
- [ ] 3.3 Filter change-feed reads by current `read` access while advancing the cursor; verify with the revoked-before-read test
- [ ] 3.4 Write `parent` tuple rewrites through the outbox on move; verify with the move-out-of-shared-folder test
- [ ] 3.5 Enforce RBAC product permissions from token claims (`drive.create_shared`, `drive.admin.audit`); verify with tests for member vs. guest drive creation
- [ ] 3.6 Audit every denied decision; verify that a denied download writes an entry with outcome `denied` and no content
- [ ] 3.7 Add the listing perf budget test (1,000 children, p99 < 150 ms per page) to CI; verify it passes on the compose stack

## 4. Sharing

- [ ] 4.1 Add migrations for `permissions` and `share_index`, plus the outbox relationship payload; verify with `sqlx migrate run` and an sqlx offline check
- [ ] 4.2 Implement the grant, list (direct + inherited with source), change-role and revoke use cases with outbox delivery and compensating rollback; verify with integration tests including the Pyloros-unavailable 503 scenario leaving no rows
- [ ] 4.3 Enforce the last-owner rule and the subject-type role restrictions; verify with the 409 and 422 tests
- [ ] 4.4 Implement transfer ownership; verify the previous owner ends up `editor` and a non-owner gets 403
- [ ] 4.5 Implement `GET /v1/shared-with-me` merging `share_index` and `lookup_resources` (limit 10,000, truncation flag); verify with tests for direct, group, org and revoked shares
- [ ] 4.6 Emit `permission.added|removed` events and audit entries; verify via change-feed and audit assertions in the integration tests
- [ ] 4.7 Expose the endpoints in OpenAPI with problem+json errors and document them in `docs/api/sharing.md`; verify the OpenAPI diff check passes in CI

## 5. Share links

- [ ] 5.1 Add the `share_links` migration; implement creation with hashed token, Argon2id password hash and a one-time token return; verify that no read endpoint ever returns the token
- [ ] 5.2 Implement `GET /v1/s/{token}` resolution and subtree scoping with the `ltree` root check; verify with the browse-inside and escape-subtree tests
- [ ] 5.3 Enforce expiry, revocation, download cap, creator-access loss and trashed-node rules as 410; verify with one test per rule
- [ ] 5.4 Add password rate limiting (per token + IP) and constant-time responses for unknown tokens; verify with the 429 test and a timing test with a tolerance bound
- [ ] 5.5 Implement list and revoke; record `link.created|revoked` events and per-download audit entries; verify with integration tests
- [ ] 5.6 Document share links in `docs/api/share-links.md`; verify the examples run with `curl` against compose

## 6. File requests

- [ ] 6.1 Add the `file_requests` migration and the create, list, update, close and delete use cases; verify with integration tests including viewer → 403
- [ ] 6.2 Implement `GET /v1/r/{token}` and `POST /v1/r/{token}/uploads` on the tus pipeline, with per-uploader subfolders and collision-safe names; verify with the same-user-same-day and duplicate-name tests
- [ ] 6.3 Enforce size, count, total, MIME (content-sniffed), expiry, closed and sign-in rules; verify with one test per rule, including the disguised executable
- [ ] 6.4 Add per-IP and per-token rate limits with `Retry-After`; verify with the burst test
- [ ] 6.5 Add ClamAV to compose, a `VirusScanPort` with a clamd adapter, quarantine on commit and the `virus_scan` job; verify that an EICAR upload never appears and a clean upload appears with a `file_request.upload_received` event
- [ ] 6.6 Verify that the request token cannot list, read, overwrite or delete anything; verify with a negative test per endpoint family
- [ ] 6.7 Document file requests in `docs/api/file-requests.md`; verify the examples run against compose

## 7. Web sharing screens

- [ ] 7.1 Regenerate the API client from OpenAPI; verify `svelte-check` passes
- [ ] 7.2 Build `ShareDialogVM` and its view (grants, inherited sources, roles, revoke, transfer); verify with Vitest view-model tests using fake services, including the 409 error state
- [ ] 7.3 Build `LinkManagerVM` and its view (create, copy-once, list, revoke); verify with Vitest tests
- [ ] 7.4 Build `FileRequestManagerVM` and its view; verify with Vitest tests
- [ ] 7.5 Build `SharedWithMeVM` with live updates from the change feed; verify with a Vitest test that feeds a fake `permission.added` event
- [ ] 7.6 Build the public `/s/[token]` and `/r/[token]` routes with `PublicLinkVM` and `PublicUploadVM`; verify with Vitest tests and Testing Library tests for the password prompt and client-side limit checks
- [ ] 7.7 Document the sharing screens in `web/README.md`; verify the screenshots and steps match the running app

## 8. Exit gate

- [ ] 8.1 Role × endpoint authz matrix passes in CI against the pinned Pyloros image
- [ ] 8.2 Pyloros contract tests pass in CI for both the Pyloros adapter and the fake
- [ ] 8.3 Listing perf budget test passes in CI
- [ ] 8.4 Playwright flows pass against compose: share a folder and open it as the grantee; create and open a password link; create a file request, upload anonymously, and see the file after the scan as owner
- [ ] 8.5 `openspec validate --all --strict`, `cargo clippy -D warnings`, `cargo test` and the web test suite pass; ROADMAP.md phase 2 marked done
- [ ] 8.6 Remove `application/src/not_wired.rs` and the default bodies of the phase-2 `Tx` accessors (`outbox`, `permissions`, `share_index`, `share_links`, `file_requests`), so a `PgTx` that misses one fails to compile instead of answering 501; verify the workspace builds
