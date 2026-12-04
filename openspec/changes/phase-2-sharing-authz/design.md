# Design: Phase 2 — Sharing & authorization

## Context

After phase 1, Rustdrive verifies Pyloros tokens (`authentication`), scopes all data to a tenant (`tenancy`), and gives only drive owners and organizers access. Every use case already sits behind the application core (D1) and writes one event per state change (D9). Phase 2 replaces that owner-only check with Pyloros ReBAC (D5) and adds the sharing surfaces. The full model is in [docs/architecture.md](../../../docs/architecture.md#rebac-model-per-file-and-folder).

## Goals / Non-Goals

**Goals:**
- One `AuthzPort` that every use case calls, so phase 4 interfaces get authorization for free (backed by `RebacPort`, D-2.1).
- Listing latency within the 150 ms p99 budget despite a remote authorization service.
- Share links and file requests that never touch the ReBAC graph.
- A reproducible Pyloros setup, including the ReBAC model, in every environment.

**Non-Goals:**
- Comments, metadata and search features (phase 3); SSE and webhooks (phase 5); WASM pre-commit hooks on file-request uploads (phase 5).
- A second authorization backend. CyberdyneAuth stays in the backlog behind the same port.

## Decisions

### D-2.1 `AuthzPort` stays the use-case port; `RebacPort` below it (D1, D5, B1)

Use cases keep calling the phase-1 `AuthzPort` (`node_access`, `nodes_access`, `drive_access`, `readable_drives`, each taking a `RequestContext` and answering `Option<Access>`). Its new implementation, `RebacAuthz` in `application/src/authz`, answers it through a lower-level port that speaks the ReBAC graph:

```rust
trait RebacPort {
    async fn check(&self, check: &Check) -> Result<Decision, RebacError>;
    async fn check_bulk(&self, checks: &BulkCheck) -> Result<Vec<Decision>, RebacError>; // ≤ 100, one user
    async fn lookup_resources(&self, lookup: &Lookup, page: &LookupPage) -> Result<ResourcePage, RebacError>; // ≤ 1,000 per page
    async fn write(&self, batch: &RelationshipBatch) -> Result<(), RebacError>; // ≤ 100 operations
}
enum Decision { Allowed, Denied, Undetermined }
enum RebacError { Unavailable(String), Rejected(String) }
```

`Check`, `BulkCheck`, `Lookup` and `RelationshipBatch` are domain values whose constructors reject cross-tenant input and requests over Pyloros' limits, so no adapter ever receives one (task 2.6). Pyloros' check is per user, so a bulk check names one user and up to 100 `(permission, object)` items. `Undetermined` (Pyloros' hop or work limit, or an item it could not evaluate) and `Unavailable` both become `AppError` `unavailable` → 503, never a denial or an allow; `Rejected` (a request Pyloros refused as malformed) is an internal error.

`RebacAuthz` asks for the four levels of each object in one bulk check (25 objects per call) and returns the highest allowed one; objects of another tenant answer `None` without a call. `readable_drives` pages `lookup_resources`. The Pyloros adapter calls only documented endpoints in Pyloros' `openapi/rebac.yaml`: `check`, `check/bulk`, `lookup-resources`, `lookup-subjects`, and relationship writes. An in-memory evaluator (`FakeRebac`) implements the same port for unit tests and evaluates the D-2.2 model locally, including the hop and work limits. Use cases ask for a domain `Access` (`Read < Comment < Write < Manage`) and never build Pyloros payloads. The phase-1 Postgres `AuthzPort` stays as `authz.backend = "postgres"` for development without Pyloros until the phase-2 exit gate, then it is removed.

### D-2.2 Model mapping and the drive → folder bridge

Folders and files inherit through `parent: [folder, drive]` with `{"via": "parent", "permission": "<p>"}`. Pyloros' model validator (`valid_proof` in `src/profile/rebac/model.rs`, verified at commit 7b0b5ff) requires every object type a `via` relation can point to to declare the target permission; otherwise the model install fails with "Invalid permission path". The architecture doc's original model, where `drive` defines only `manage` and `read`, would therefore be rejected.

Decision: give `drive` all four permissions, so every `via parent` lookup resolves on both parent types. Mixed parent types are allowed, so no hidden root folder is needed:

```json
"drive": {
  "permissions": {
    "manage":  [{"relation": "organizer"}],
    "write":   [{"relation": "organizer"}],
    "comment": [{"relation": "organizer"}],
    "read":    [{"relation": "organizer"}, {"relation": "member"},
                {"via": "member_group", "permission": "member"}, {"via": "org", "permission": "member"}]
  }
}
```

Shared-drive members get `read` only. An editor role on a shared drive is a grant on its root folder, which keeps the drive type small. The first task of this change installs the model on the pinned Pyloros image as a contract test: the model is accepted, organizer → drive → folder → file yields `manage` on the file, and a variant with `drive` missing `write` is rejected.

Traversal limits (`src/profile/rebac/check.rs`): a check stops after 16 hops and 1,024 work units and then returns 503, not a denial. The phase-1 nesting cap of 14 folder levels keeps the longest path (file → 14 folders → drive → group or org) within 16 hops. A 503 from Pyloros maps to a 503 from Rustdrive, never to an allow. Other limits used by this design: `check/bulk` 100 items, `lookup-resources` 10,000 results at up to 1,000 per page, relationship batches 100 operations.

### D-2.3 Pyloros setup script extended with the model (D5)

The phase-0 `deploy/pyloros/setup.sh` (`cyberauth` CLI) already registers resources, scopes and clients. This change adds:

1. `deploy/pyloros/rebac-model.json`, the model above, versioned in the repo.
2. A step that runs `PUT /api/v1/clients/me/rebac/model` with the service client's credentials. It is idempotent: it compares the installed model's hash and skips when they are equal.
3. The role catalog's product permissions (`drive.create_shared`, `drive.admin.audit`, …) mapped onto `rustdrive:admin|member|guest`.
4. A `--check` mode that CI runs to fail when the installed model differs from the repo copy.

Model changes after release go through a new OpenSpec change, with a migration note for existing relationships.

### D-2.4 Relationship writes through the outbox (D6, D9, B3, B4)

Phase 1 has no outbox, so this change adds the `relationship_outbox` table and its `RelationshipOutbox` port (reached through the unit of work's `Tx`, like every repository). A use case that changes the graph runs one Postgres transaction. It writes the domain rows (permission record, `share_index` row, or the node itself), the event (`permission.added`), the audit entry, and an outbox row holding the relationship batch. After commit, the request path delivers the outbox row synchronously within `authz.pyloros.write_timeout_ms` (2 s):

- On success, the outbox row is marked delivered, the local decision cache is cleared, and the request returns 201.
- On failure, a compensating transaction deletes the domain rows and marks the outbox row cancelled; the request returns 503. The relay singleton delivers rows left `pending` by a crash, oldest first (outbox id order).

This gives the specified behavior: a returned 201 means Pyloros has the relationship.

Every node has a `parent` tuple (B3). Create, upload commit, copy, restore and move write it through the same outbox and the same synchronous delivery, so a caller who creates a file in a shared folder can read it at once; on a Pyloros failure they compensate and answer 503. A move rewrites one `parent` tuple: delivery deletes the old tuple and writes the new one in a single Pyloros write. A resumable `rebac_backfill` singleton writes the tuples of phase-1 drives (organizer, member) and nodes and records its progress in `rebac_backfill_progress`, so existing data works after the upgrade.

### D-2.5 Checks in the hot paths

| Path | Mechanism |
| --- | --- |
| Single object (get, download, update) | `check` through `CachedRebac`, a decorator over `RebacPort` in `application` holding a `moka` cache keyed `(tenant, subject, perm, object)`, TTL `authz.cache_ttl_seconds` (5 s). Only `Allowed` and `Denied` are cached, never `Undetermined` or errors. Cleared locally on outbox delivery, and on other nodes within 2 s by the `EventBus` (`permission.*`, `file.moved`, `node.*` events) |
| Folder listing | Page up to 100 children from Postgres (replica), one `check_bulk` per page, drop denied, continue until the page is full or the folder ends; the cursor encodes the last checked child |
| Parent readable shortcut | If the caller can `read` the folder, children are readable by inheritance; skip the bulk check |
| Shared with me | `share_index(tenant, subject_kind, subject_id, node_id, role, shared_at)` for user grants; `lookup_resources` (limit 10,000) for group and org grants, merged and ordered by `shared_at` |
| Change feed | Events paged from Postgres, `check_bulk` on distinct node ids per page |
| Cross-tenant | Rejected in the domain before any port call: the constructors of `Check`, `BulkCheck`, `Relationship` and `RelationshipBatch` refuse objects and subjects of another tenant, and `RebacAuthz` drops them as unreadable |

Denied decisions emit an audit entry through the existing `AuditLog` port. Errors from Pyloros map to `RebacError::Unavailable` → `AppError` `unavailable` → 503 (fail closed).

The `EventBus` port (B4) carries Postgres `LISTEN/NOTIFY` wake-ups holding only the committed event `seq`; a subscriber re-reads events after its last seen `seq`, so a lost wake-up costs a re-read, not correctness. A subscriber that fell behind is told to resynchronize. Phase 5 (SSE, webhooks) reuses the bus.

### D-2.6 Share links and file requests resolve locally

Tokens are 32 random bytes, base64url. Postgres stores `SHA-256(token)`. Passwords are hashed with Argon2id. A `LinkGrant { node, role, root }` is built from the row and checked by a pure domain function: the target must be the root or have the root in its `ltree` path. Neither path calls `AuthzPort`. The creator's continued `manage` is the one ReBAC check, cached like any other. Rate limits (password attempts, anonymous uploads) use a per-node token bucket plus a Postgres counter per token, so limits hold across nodes within a small margin.

### D-2.7 File-request uploads reuse the upload pipeline

`POST /v1/r/{token}/uploads` creates a tus upload bound to the request. The commit runs the normal phase-1 pipeline with two additions: the node is created with `quarantined = true` (hidden from listings and the change feed), and a `virus_scan` job is queued. The `virus_scan` worker streams the decrypted bytes to ClamAV (`clamd` INSTREAM, through a `VirusScanPort`). On clean, it clears quarantine and writes `file.created` and `file_request.upload_received` in one transaction. On infected, it deletes the node and its blob reference and writes an audit entry. Content type is sniffed from the first 4 KiB, before encryption completes.

### D-2.8 Web screens (D11)

New view models: `ShareDialogVM`, `LinkManagerVM`, `FileRequestManagerVM`, `SharedWithMeVM`, `PublicLinkVM`, `PublicUploadVM`. Public routes `/s/[token]` and `/r/[token]` use a `PublicApiClient` without a bearer token. `PublicUploadVM` reuses `UploadService` (tus) with the request token as credential.

### D-2.9 Decisions taken before wave 1 (B1–B12)

Phase 1 shipped code that differs from what D-2.1 to D-2.5 first assumed. These decisions, recorded in [streams.md](streams.md) section 0, settle the differences; every stream treats them as fixed.

| # | Decision |
| --- | --- |
| B1 | The phase-1 `AuthzPort` stays the use-case boundary. D-2.1's trait becomes the lower-level `RebacPort`; `RebacAuthz` implements `AuthzPort` on top of it. The phase-1 Postgres `authz.rs` stays as `authz.backend = "postgres"` until the phase-2 exit gate |
| B2 | `Access` gains `Comment`, ordered `Read < Comment < Write < Manage`. Roles map viewer → Read, commenter → Comment, editor → Write, owner → Manage; drive organizer → Manage, drive member → Read |
| B3 | Every node gets a `parent` tuple through the outbox, delivered synchronously like grants (D-2.4); a resumable `rebac_backfill` singleton covers phase-1 data |
| B4 | This change adds the `EventBus` port (LISTEN/NOTIFY wake-ups carrying only the event `seq`) and the `relationship_outbox` table; phase 1 had neither |
| B5 | Groups are ReBAC `group` objects that Rustdrive writes, administered through `/v1/admin/groups` (create, delete, add and remove member) behind the `drive.admin.groups` permission. Tokens carry no group claims |
| B6 | Pyloros CI jobs are gated on the `PYLOROS_READ_TOKEN` repository secret and skip with a notice without it; PR CI then runs the contract suite against the in-memory evaluator only. The phase-2 exit gate (8.1, 8.2, 8.4) needs the secret |
| B7 | The decision cache is `CachedRebac`, a `moka` decorator over `RebacPort` in `application`, keyed `(tenant, subject, permission, object)`, TTL 5 s, cleared on outbox delivery and by the `EventBus`. Errors and undetermined answers are never cached. `Unavailable` → 503, never a denial or an allow |
| B8 | Share links and file requests never call `RebacPort`, except for the creator's continued `manage` check. Tokens are 32 random bytes, base64url, stored as SHA-256; passwords are Argon2id. Unknown, expired and wrong-password answers take the same time. The public routes take a `PublicToken` extractor: a path segment that is not a 43-character base64url token answers 404 like an unknown token |
| B9 | Quarantine is a node column (`nodes.quarantined`, partial index). Listings, the change feed, search and `node_access` treat quarantined nodes as nonexistent to everyone but the `virus_scan` job; the internal `quarantined` error answers 404 |
| B10 | ClamAV runs as a pinned `clamav/clamav` image with a pre-baked signature database. `VirusScanPort` has a fake that flags the EICAR string; the real clamd adapter has its own CI job |
| B11 | A15 stays: no `read` → 404; `read` without the needed permission → 403. It applies to share-link and file-request scoping too (a link that cannot reach a node → 404) |
| B12 | Migrations 0300–0349 create every phase-2 table (`groups`, `group_members`, `permissions`, `share_index`, `relationship_outbox`, `rebac_backfill_progress`, `share_links`, `file_requests`, `file_request_uploads`, `nodes.quarantined`). Later streams add theirs in reserved ranges (0350–0469) |

New error codes: `last_owner` (409), `invalid_role_for_subject` (422), `invalid_subject` (422, a subject of another tenant or of an unknown kind), `link_gone` (410, also for expired or closed file requests), `rate_limited` (429 with `Retry-After`), `password_required` (401 without a `WWW-Authenticate` challenge, for a password-protected link), and `quarantined` (internal only, never sent). `unavailable` (503) exists since phase 1.

## Risks / Trade-offs

| Risk (register) | Mitigation in this change |
| --- | --- |
| Pyloros still under development | Adapter uses only `openapi/rebac.yaml` endpoints; contract tests run against a pinned Pyloros image in CI; the in-memory fake must pass the same contract suite |
| ReBAC call volume and latency on listings | `check_bulk` per page, 5 s decision cache, parent-readable shortcut, local `share_index`, Pyloros co-located in compose; perf budget test (1,000 children, p99 < 150 ms per page) in CI |
| Anonymous file-request abuse | Per-IP and per-token rate limits, size, count and total caps, content sniffing, quarantine until the ClamAV scan passes, expiry and close |
| Drive → folder bridge rejected by Pyloros | Resolved: `drive` declares all four permissions, as Pyloros requires; contract test (task 1.1) guards it against Pyloros upgrades |
| Deep trees exceed Pyloros' 16-hop check limit | 14-level nesting cap from phase 1; contract test at maximum depth via org membership; ask Pyloros for a configurable depth limit |
| Stale allow on other nodes after revocation | Decided 2026-12-03: cross-node invalidation ships in this phase. The writing node invalidates at once; other nodes drop affected entries within 2 s from `permission.*`, `file.moved` and `node.*` events over the `EventBus` this change adds (B4). The 5 s TTL is only a backstop if a wake-up is missed |
| Compensating rollback when Pyloros write fails | The outbox row is the source of truth for retries; an integration test kills Pyloros mid-grant and asserts no orphaned `share_index` row |
