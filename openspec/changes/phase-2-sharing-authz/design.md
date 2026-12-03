# Design: Phase 2 — Sharing & authorization

## Context

After phase 1, Rustdrive verifies Pyloros tokens (`authentication`), scopes all data to a tenant (`tenancy`), and gives only drive owners and organizers access. Every use case already sits behind the application core (D1) and writes one event per state change (D9). Phase 2 replaces that owner-only check with Pyloros ReBAC (D5) and adds the sharing surfaces. The full model is in [docs/architecture.md](../../../docs/architecture.md#rebac-model-per-file-and-folder).

## Goals / Non-Goals

**Goals:**
- One `AuthzPort` that every use case calls, so phase 4 interfaces get authorization for free.
- Listing latency within the 150 ms p99 budget despite a remote authorization service.
- Share links and file requests that never touch the ReBAC graph.
- A reproducible Pyloros setup, including the ReBAC model, in every environment.

**Non-Goals:**
- Comments, metadata and search features (phase 3); SSE and webhooks (phase 5); WASM pre-commit hooks on file-request uploads (phase 5).
- A second authorization backend. CyberdyneAuth stays in the backlog behind the same port.

## Decisions

### D-2.1 `AuthzPort` in `application`, Pyloros adapter in `adapters/auth-pyloros` (D1, D5)

```rust
trait AuthzPort {
    async fn check(&self, subj: Subject, perm: Permission, obj: ObjectRef) -> Result<Decision>;
    async fn check_bulk(&self, subj: Subject, perm: Permission, objs: &[ObjectRef]) -> Result<Vec<Decision>>; // ≤ 100
    async fn lookup_resources(&self, subj: Subject, perm: Permission, ty: ObjectType, limit: u32) -> Result<Page<ObjectRef>>;
    async fn write(&self, batch: RelationshipBatch) -> Result<WriteToken>;
}
```

The adapter calls only documented endpoints in Pyloros' `openapi/rebac.yaml`: `check`, `check/bulk`, `lookup-resources`, `lookup-subjects`, and relationship writes. An in-memory fake implements the same trait for unit tests and evaluates the model locally. Use cases ask for a domain `Permission` (`Read`, `Comment`, `Write`, `Manage`) and never build Pyloros payloads.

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

### D-2.4 Relationship writes through the outbox (D6, D9)

A sharing use case runs one Postgres transaction. It writes the domain row (permission record, `share_index` row), the event (`permission.added`), the audit entry, and an outbox row holding the relationship batch. After commit, the request path delivers the outbox row synchronously with a 2 s timeout:

- On success, the outbox row is marked delivered, the local decision cache is invalidated, and the request returns 201.
- On failure, a compensating transaction deletes the domain rows and marks the outbox row cancelled; the request returns 503. A background relay retries rows left `pending` by a crash, in per-node order.

This gives the specified behavior: a returned 201 means Pyloros has the relationship.

Moves rewrite one `parent` tuple through the same outbox. Delivery deletes the old tuple and writes the new one in a single Pyloros write.

### D-2.5 Checks in the hot paths

| Path | Mechanism |
| --- | --- |
| Single object (get, download, update) | `check` via a `moka` cache keyed `(tenant, subject, perm, object)`, TTL 5 s, invalidated locally on write and on other nodes from the event stream (`EventBus` LISTEN/NOTIFY) within 2 s |
| Folder listing | Page up to 100 children from Postgres (replica), one `check_bulk` per page, drop denied, continue until the page is full or the folder ends; the cursor encodes the last checked child |
| Parent readable shortcut | If the caller can `read` the folder, children are readable by inheritance; skip the bulk check |
| Shared with me | `share_index(tenant, subject_kind, subject_id, node_id, role, shared_at)` for user grants; `lookup_resources` (limit 10,000) for group and org grants, merged and ordered by `shared_at` |
| Change feed | Events paged from Postgres, `check_bulk` on distinct node ids per page |
| Cross-tenant | Rejected in the domain before any port call |

Denied decisions emit an audit entry through the existing `AuditLog` port. Errors from Pyloros map to `AuthzError::Unavailable` → 503 (fail closed).

### D-2.6 Share links and file requests resolve locally

Tokens are 32 random bytes, base64url. Postgres stores `SHA-256(token)`. Passwords are hashed with Argon2id. A `LinkGrant { node, role, root }` is built from the row and checked by a pure domain function: the target must be the root or have the root in its `ltree` path. Neither path calls `AuthzPort`. The creator's continued `manage` is the one ReBAC check, cached like any other. Rate limits (password attempts, anonymous uploads) use a per-node token bucket plus a Postgres counter per token, so limits hold across nodes within a small margin.

### D-2.7 File-request uploads reuse the upload pipeline

`POST /v1/r/{token}/uploads` creates a tus upload bound to the request. The commit runs the normal phase-1 pipeline with two additions: the node is created with `quarantined = true` (hidden from listings and the change feed), and a `virus_scan` job is queued. The `virus_scan` worker streams the decrypted bytes to ClamAV (`clamd` INSTREAM, through a `VirusScanPort`). On clean, it clears quarantine and writes `file.created` and `file_request.upload_received` in one transaction. On infected, it deletes the node and its blob reference and writes an audit entry. Content type is sniffed from the first 4 KiB, before encryption completes.

### D-2.8 Web screens (D11)

New view models: `ShareDialogVM`, `LinkManagerVM`, `FileRequestManagerVM`, `SharedWithMeVM`, `PublicLinkVM`, `PublicUploadVM`. Public routes `/s/[token]` and `/r/[token]` use a `PublicApiClient` without a bearer token. `PublicUploadVM` reuses `UploadService` (tus) with the request token as credential.

## Risks / Trade-offs

| Risk (register) | Mitigation in this change |
| --- | --- |
| Pyloros still under development | Adapter uses only `openapi/rebac.yaml` endpoints; contract tests run against a pinned Pyloros image in CI; the in-memory fake must pass the same contract suite |
| ReBAC call volume and latency on listings | `check_bulk` per page, 5 s decision cache, parent-readable shortcut, local `share_index`, Pyloros co-located in compose; perf budget test (1,000 children, p99 < 150 ms per page) in CI |
| Anonymous file-request abuse | Per-IP and per-token rate limits, size, count and total caps, content sniffing, quarantine until the ClamAV scan passes, expiry and close |
| Drive → folder bridge rejected by Pyloros | Resolved: `drive` declares all four permissions, as Pyloros requires; contract test (task 1.1) guards it against Pyloros upgrades |
| Deep trees exceed Pyloros' 16-hop check limit | 14-level nesting cap from phase 1; contract test at maximum depth via org membership; ask Pyloros for a configurable depth limit |
| Stale allow on other nodes after revocation | Decided 2026-12-03: cross-node invalidation ships in this phase. The writing node invalidates at once; other nodes drop affected entries within 2 s from `permission.*` and `file.moved` events over the phase-1 `EventBus`. The 5 s TTL is only a backstop if a wake-up is missed |
| Compensating rollback when Pyloros write fails | The outbox row is the source of truth for retries; an integration test kills Pyloros mid-grant and asserts no orphaned `share_index` row |
