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

`Check`, `BulkCheck`, `Lookup` and `RelationshipBatch` are domain values with private fields whose constructors reject cross-tenant input and requests over Pyloros' limits, so no adapter ever receives one (task 2.6). A relationship's subject is a `ScopedSubject`, which has private fields and exactly three origins: `ScopedSubject::caller` (the tenant and subject of the verified token), `ScopedSubject::org_of` (the tenant record) and `ScopedSubject::resolve` (a `SubjectRecord` returned by a tenant-scoped lookup, such as the group repository or the member directory; an unknown subject and a subject of another tenant both fail as 422 `invalid_subject`). Pyloros object ids do not carry the tenant, so this is what keeps another tenant's group out of a grant. Lookup answers are built with `ObjectRef::found_by`, in the lookup's tenant. Pyloros' check is per user, so a bulk check names one user and up to 100 `(permission, object)` items. `Undetermined` (Pyloros' hop or work limit, or an item it could not evaluate) and `Unavailable` both become `AppError` `unavailable` → 503, never a denial or an allow; `Rejected` (a request Pyloros refused as malformed) is an internal error.

`RebacAuthz` asks for the four levels of each object in one bulk check (25 objects per call) and returns the highest allowed one; objects of another tenant answer `None` without a call. For many nodes (listings) it first checks each parent of two or more of them: a node holds at least its parent's level through `parent`, so only the higher levels are checked, none below a managed folder, in bulks of up to 100 items. A drive's access is its own level raised by its root folder's up to `write`, checked in the same bulk: a shared-drive member (`drive#member` plus the root-folder `editor` grant, D-2.2) keeps the phase-1 `write` on the drive, `manage` comes only from the drive, and a root-folder grant without read on the drive opens nothing. `readable_drives` takes candidate drives from Postgres membership rows (the phase-1 `AuthzPort`) and confirms each with the same bulk check; it never pages `lookup_resources` (D-2.5). The Pyloros adapter calls only documented endpoints in Pyloros' `openapi/rebac.yaml`: `check`, `check/bulk`, `lookup-resources`, `lookup-subjects`, and relationship writes. An in-memory evaluator (`FakeRebac`) implements the same port for unit tests and evaluates the D-2.2 model locally, including the hop and work limits (a work unit per rule and per relationship row followed) and the lookup walk budget, so tests see the same 503s as production. Use cases ask for a domain `Access` (`Read < Comment < Write < Manage`) and never build Pyloros payloads. The phase-1 Postgres `AuthzPort` stays as `authz.backend = "postgres"` for development without Pyloros until the phase-2 exit gate, then it is removed.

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

Shared-drive members get `read` from the drive type. An editor role on a shared drive is a grant on its root folder, which keeps the drive type small. Phase-1 shared-drive members have `write` (docs/authz.md, `DriveRole::access`), so a `member` of a shared drive is written as two relationships: `drive#member` and an `editor` grant on the drive's root folder. The membership use cases write both from phase 2 on, `rebac_backfill` writes both for existing `drive_members` rows (B3), and removing a member or promoting them to organizer deletes the root grant. A contract test asserts that a phase-1 member still has `write` after the backfill. The first task of this change installs the model on the pinned Pyloros image as a contract test: the model is accepted, organizer → drive → folder → file yields `manage` on the file, and a variant with `drive` missing `write` is rejected.

Traversal limits (`src/profile/rebac/check.rs`): a check stops after 16 hops and 1,024 work units and then returns 503, not a denial. The phase-1 nesting cap of 14 folder levels keeps the longest path (file → 14 folders → drive → group or org) within 16 hops. A 503 from Pyloros maps to a 503 from Rustdrive, never to an allow. Other limits used by this design: `check/bulk` 100 items, relationship batches 100 operations, and `lookup-resources` pages of up to 1,000. A lookup walks backwards from the user's own relationships over every object relationship and answers 503, never a partial list, once the walk passes 16 hops, 10,000 reached objects or 20,000 relationship rows (`src/profile/rebac/lookup.rs`). Because every node has a `parent` tuple, one membership of a drive with more than 10,000 nodes exhausts it, so listings never rely on it (D-2.5).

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
- On failure, a compensating transaction deletes the domain rows and marks the outbox row cancelled; the request returns 503. When the outcome is unknown (a timeout or a 5xx, after which the write may have landed), the same transaction also enqueues the inverse batch (`RelationshipBatch::inverse`: writes become deletes and deletes become writes), which the request path delivers at once like any entry and the relay retries if needed. A `Rejected` answer changed nothing, so it only cancels.

Delivery rules, enforced by the `RelationshipOutbox` port so that the request path and the relay never race:

1. One deliverer per entry. A deliverer first claims the entry, which sets a lease (`lease_token`, `lease_until`): the request path with `claim(tenant, id, lease)`, the relay with `claim_pending(older_than, lease, limit)`. `mark_delivered`, `cancel`, `record_failure` and `release` take the claim and change nothing once its lease was lost. The lease outlives the 2 s write timeout by a margin.
2. Commit order per object. An entry is claimable only while no older pending entry of its tenant changes one of its objects (the `objects` column), so a revocation is never overtaken by an earlier grant and a grant is never re-sent after a later revocation. The relay may claim a chain of such entries together, delivers them in id order, and releases the rest of the chain at the first failure. If the request path cannot claim its entry because an older change to the same object is still pending, it leaves the entry to the relay, which delivers both in order. Sharing changes (grants, role changes, revocations, transfers, group membership and deletion) must be in force on return, so they wait instead (`Relationships::deliver_in_force`): they claim the entry once the older ones are delivered, or see the relay deliver it, within the claim lease, and are compensated with 503 past that.
3. The relay waits for the request path: it takes an unleased entry only once it is older than `authz.pyloros.write_timeout_ms`, and a leased one only once the lease has expired.
4. Other nodes' decision caches. Another node clears a tenant's cached decisions when the event bus reports one of that tenant's graph-changing events, and stores none for `authz.pyloros.write_timeout_ms` plus the lease margin (`DELIVERY_MARGIN`, 1 s, in `wiring/authz.rs`; the outbox lease uses the same margin), D-2.5. A delivery that can land after that window — a relay retry, the inverse batch of a compensation, a request-path delivery that outlived the margin — must therefore append an invalidating event of the entry's tenant in its `mark_delivered` or `cancel` transaction (a feed-hidden kind listed in `INVALIDATING_KINDS`). Otherwise other nodes see the change only when their entries expire (up to `authz.cache_ttl_seconds`). Owned by W2-OUTBOX; tested by a relay delivery that other nodes' caches see within 2 s.

This gives the specified behavior: a returned 201 means Pyloros has the relationship.

Every node has a `parent` tuple (B3). Create, upload commit, copy, restore and move write it through the same outbox and the same synchronous delivery, so a caller who creates a file in a shared folder can read it at once; on a Pyloros failure they compensate and answer 503. A move rewrites one `parent` tuple: delivery deletes the old tuple and writes the new one in a single Pyloros write. A resumable `rebac_backfill` singleton writes the tuples of phase-1 drives (organizer; member as `drive#member` plus an `editor` grant on the root folder, D-2.2) and nodes and records its progress in `rebac_backfill_progress`, so existing data keeps its phase-1 access after the upgrade.

Two failures keep their entries pending for the relay instead of cancelling them: creating a drive, which is not undone (there is no drive delete), and restoring an item to the drive root because its folder is gone, which goes back to the trash but stays at the root. Use cases enqueue even when `authz.backend = "postgres"`; nothing delivers those entries until Pyloros is configured, and the relay then delivers them in order (a GIN index on the pending entries' `objects` keeps the commit-order check cheap while that backlog drains; a prune singleton deletes settled entries after 7 days).

A compensation runs after the commit, so it locks the changed rows and undoes the operation only while they still hold what it wrote (member row version, node revision and parent, a created subtree with nothing added). Otherwise a later change built on it: the compensation keeps the domain as it is and sends the failed entry to the relay, which delivers it before the later entries, so the graph converges on the domain state. A batch Pyloros rejects is marked `failed` (migration 0350) and no longer holds back later changes to its objects; the relay retries an unknown outcome with exponential backoff (`retry_at`). Entries the relay delivers are announced with a hidden `relationships.delivered` event and an `EventBus` wake-up, so other nodes drop decisions cached before the late delivery (B7).

### D-2.5 Checks in the hot paths

| Path | Mechanism |
| --- | --- |
| Single object (get, download, update) | `check` through `CachedRebac`, a decorator over `RebacPort` in `application` holding a `moka` cache keyed `(tenant, subject, perm, object)`, TTL `authz.cache_ttl_seconds` (5 s). Only `Allowed` and `Denied` are cached, never `Undetermined` or errors. Cleared per tenant: locally on outbox delivery, and on other nodes within 2 s by the `EventBus` (`permission.added`, `permission.removed`, `file.moved`, `file.restored`, `drive.member_added`, `drive.member_removed`, and the hidden `relationships.delivered` the outbox relay appends after a late delivery, of that tenant; creations only add access and are left out), so one busy tenant does not switch the cache off for the others. Every clear bumps a generation counter, and an answer computed while the generation moved is not stored, so a check in flight during a revocation cannot re-insert the old allow. A clear from the bus also stores nothing of its tenants for `authz.pyloros.write_timeout_ms` plus the lease margin (D-2.4 rule 4), because the event commits before the outbox delivers the change to Pyloros; an answer to a check sent during that period is not stored either, even if it returns after it. A node waits at most 200 ms for open event writers before reading which tenants changed; past that, or when the log cannot be read, it clears every tenant |
| Folder listing | Page up to 100 children from Postgres (replica), one `check_bulk` per page, drop denied, continue until the page is full or the folder ends; the cursor encodes the last checked child. In a folder the caller cannot read, only children with a `share_index` row of the caller, a group or the organization are candidates (nothing else can be readable there), at most 1,000 checked per request, so the cost of a listing or of its 404 follows the grants, not the folder's size |
| Parent readable shortcut | If the caller can `read` the folder, children are readable by inheritance; skip the bulk check |
| Shared with me | `share_index(tenant, subject_kind, subject_id, node_id, role, shared_at)` holds every direct grant: to users, groups and the organization. The listing reads the rows of the caller, the caller's groups and the caller's organization, newest first, and confirms each page with one `check_bulk` (a revoked or quarantined node drops out). It reads at most 10,000 candidate rows per request and then answers `truncated: true`. It does not use `lookup_resources`: a group or organization grant on a folder with more than 10,000 descendants makes Pyloros' walk answer 503 |
| Readable drives | Candidate drives from Postgres membership rows, confirmed by `check_bulk`; never `lookup_resources`, whose walk from one large drive answers 503 |
| Change feed | Events of the drives the caller reads and of the drives holding nodes shared with them (`share_index`), paged 1,000 at a time from Postgres up to 10,000 per request, `check_bulk` on distinct node ids per batch; events of quarantined nodes hidden from everyone; `upToDate` tells a caught-up page from one cut short by the scan budget |
| Cross-tenant | Rejected in the domain before any port call: the constructors of `Check`, `BulkCheck`, `Relationship` and `RelationshipBatch` refuse objects and subjects of another tenant, and `RebacAuthz` drops them as unreadable |

Denied decisions emit an audit entry through the existing `AuditLog` port. Errors from Pyloros map to `RebacError::Unavailable` → `AppError` `unavailable` → 503 (fail closed).

The `EventBus` port (B4) carries Postgres `LISTEN/NOTIFY` wake-ups holding only the committed event `seq`; a subscriber re-reads events after its last seen `seq`, so a lost wake-up costs a re-read, not correctness. A subscriber that fell behind is told to resynchronize. Phase 5 (SSE, webhooks) reuses the bus.

### D-2.6 Share links and file requests resolve locally

Tokens are 32 random bytes, base64url. Postgres stores `SHA-256(token)`. Passwords are hashed with Argon2id. A `LinkGrant { root, role }` is built from the row and checked by a pure domain function, `within_subtree(root, ancestry)`: the target is reachable when its ancestry (drive root first, the node itself last, read from the tree repository) contains the link's root. Neither path calls `AuthzPort`. The creator's continued access is the one ReBAC check, cached like any other: `manage` for a share link, `write` for a file request (the permission it takes to create one). Rate limits (password attempts, failed opens, anonymous uploads) count hits in one fixed one-minute window per key in Postgres (`rate_limits`), shared by every node, so a limit holds whichever node a client reaches; up to twice the limit can pass across a window edge. Password attempts are limited per link and client and per link from every client, and are counted when they arrive (a right password gives its permit back), so concurrent guesses cannot pass a limit together. A client is its IPv4 address or its IPv6 /64. Argon2id runs are bounded per process (`links.max_concurrent_password_checks`; 503 past it). Per-IP limits key on the client address: the peer address that `serve` records, or, when the peer is one of `api.trusted_proxies`, the right-most `X-Forwarded-For` entry that is not itself a trusted proxy. Logs record the route template (`/v1/s/{token}`), never the token, and the `Rustdrive-Link-Password` header is redacted.

### D-2.7 File-request uploads reuse the upload pipeline

`POST /v1/r/{token}/uploads` is one streamed request carrying the file's bytes, up to the request's size limit and `file_requests.max_file_bytes` (1 GiB); there is no tus session, so the uploader cannot resume, list or touch the upload afterwards. Both `/v1/r` operations take an optional bearer token: a signed-in uploader is named from their identity, and a request that requires sign-in answers 401 without one. The commit runs the normal phase-1 pipeline with two additions: the node is created with `quarantined = true` (hidden from listings and the change feed), and a `virus_scan` job is queued. The `virus_scan` worker streams the decrypted bytes to ClamAV (`clamd` INSTREAM, through a `VirusScanPort`). On clean, it clears quarantine and writes `file.created` and `file_request.upload_received` in one transaction. On infected, it deletes the node and its blob reference and writes an audit entry. Content type is sniffed from the first 4 KiB, before encryption completes.

### D-2.8 Web screens (D11)

New view models: `ShareDialogVM`, `LinkManagerVM`, `FileRequestManagerVM`, `SharedWithMeVM`, `PublicLinkVM`, `PublicUploadVM`. Public routes `/s/[token]` and `/r/[token]` use a `PublicApiClient` without a bearer token. `PublicUploadVM` sends each file as one streamed `POST /v1/r/{token}/uploads` (D-2.7), with the user's bearer token when signed in.

### D-2.9 Decisions taken before wave 1 (B1–B12)

Phase 1 shipped code that differs from what D-2.1 to D-2.5 first assumed. These decisions, recorded in [streams.md](streams.md) section 0, settle the differences; every stream treats them as fixed. Where this table or D-2.1 to D-2.8 refine section 0 (B2's member grant, `readable_drives` without lookups), this document wins.

| # | Decision |
| --- | --- |
| B1 | The phase-1 `AuthzPort` stays the use-case boundary. D-2.1's trait becomes the lower-level `RebacPort`; `RebacAuthz` implements `AuthzPort` on top of it. The phase-1 Postgres `authz.rs` stays as `authz.backend = "postgres"` until the phase-2 exit gate |
| B2 | `Access` gains `Comment`, ordered `Read < Comment < Write < Manage`. Roles map viewer → Read, commenter → Comment, editor → Write, owner → Manage; drive organizer → Manage; a drive member is `drive#member` (Read) plus an `editor` grant on the root folder, so phase-1 members keep Write (D-2.2) |
| B3 | Every node gets a `parent` tuple through the outbox, delivered synchronously like grants (D-2.4); a resumable `rebac_backfill` singleton covers phase-1 data, including the root-folder `editor` grant of every shared-drive member |
| B4 | This change adds the `EventBus` port (LISTEN/NOTIFY wake-ups carrying only the event `seq`) and the `relationship_outbox` table; phase 1 had neither |
| B5 | Groups are ReBAC `group` objects that Rustdrive writes, administered through `/v1/admin/groups` (create, delete, add and remove member) behind the `drive.admin.groups` permission. Tokens carry no group claims |
| B6 | Pyloros CI jobs are gated on the `PYLOROS_READ_TOKEN` repository secret and skip with a notice without it; PR CI then runs the contract suite against the in-memory evaluator only. The phase-2 exit gate (8.1, 8.2, 8.4) needs the secret |
| B7 | The decision cache is `CachedRebac`, a `moka` decorator over `RebacPort` in `application`, keyed `(tenant, subject, permission, object)`, TTL 5 s, cleared on outbox delivery and by the `EventBus`. Errors and undetermined answers are never cached. `Unavailable` → 503, never a denial or an allow |
| B8 | Share links and file requests never call `RebacPort`, except for the creator's continued access check (`manage` for a link, `write` for a request). Tokens are 32 random bytes, base64url, stored as SHA-256; passwords are Argon2id. Unknown, expired and wrong-password answers take the same time. The public routes take a `PublicToken` extractor: a path segment that is not a 43-character base64url token answers 404 like an unknown token |
| B9 | Quarantine is a node column (`nodes.quarantined`, partial index). Listings, the change feed, search and `node_access` treat quarantined nodes as nonexistent to everyone but the `virus_scan` job; the internal `quarantined` error answers 404. The filter sits in `TreeRepo` (`get`, `get_for_update`, `find_child`, `list_children`, `list_subtree`) and the Postgres `AuthzPort`, so every use case answers 404 whatever the authorization backend, and copies of the folder leave the file out; only `get_quarantined_for_update` and the sweep's `quarantined_before` read it. The sibling-name index still counts a quarantined node, so `find_child` answering none does not mean a name is free: collision-safe naming (file-request uploads) must treat `name_conflict` from the insert as taken and try the next suffix. An infected file is deleted with an audited `file.infected` event that is never in the change feed. A node still quarantined `virus_scan.quarantine_max_age_hours` (72) after its upload (its job dead-lettered and not requeued) is deleted by the `virus_scan.sweep` singleton with an audited `file.quarantine_expired`, also never in the change feed, so it does not hold its storage and name forever |
| B10 | ClamAV runs as a pinned `clamav/clamav` image with a pre-baked signature database. `VirusScanPort` has a fake that flags the EICAR string; the real clamd adapter has its own CI job, whose clamd loads only an EICAR signature from the repository (no `freshclam`, ready in about a second). Each step of a scan (connect, each chunk, the verdict) has a deadline (`virus_scan.timeout_seconds`, above clamd's `MaxScanTime`), so the time allowed grows with the file; a timeout or a clamd error retries the job. Fail closed: clamd runs with `AlertExceedsMax`, and content clamd cannot scan whole (over `virus_scan.max_stream_bytes`, `StreamMaxLength`, or a scan limit, reported as `Heuristics.Limits.Exceeded.*`) dead-letters the job and stays quarantined until the sweep; a reply after an incomplete stream counts only as a refusal or a detection, never as clean. With `AlertEncrypted`, content clamd cannot decrypt is deleted like infected content. Startup refuses a `max_stream_bytes` below `file_requests.max_file_bytes`, and `backend = "fake"` without `virus_scan.allow_fake` (the build has no environment profile, so the opt-in is the dev/test gate; the worker logs a warning while the fake is active) |
| B11 | A15 stays: no `read` → 404; `read` without the needed permission → 403. It applies to share-link and file-request scoping too (a link that cannot reach a node → 404) |
| B12 | Migrations 0300–0349 create every phase-2 table (`groups`, `group_members`, `permissions`, `share_index`, `relationship_outbox`, `rebac_backfill_progress`, `share_links`, `file_requests`, `file_request_uploads`, `nodes.quarantined`). Later streams add theirs in reserved ranges (0350–0469) |

Owners: the owner of a personal drive owns every node in it through the drive (`drive#organizer`, so `manage` whatever the node's grants say), and a user grant may give `owner` to further users. `transfer-ownership` gives one user an `owner` grant and turns the caller's grant into a lesser role: a caller who owned the node by a grant loses `manage`, while the drive's owner keeps it through the drive, so their transfer adds an owner. The last owner grant cannot be revoked or downgraded (`last_owner`), except by the drive's owner, who still owns the node.

New error codes: `last_owner` (409), `invalid_role_for_subject` (422), `invalid_subject` (422, a subject of another tenant or of an unknown kind), `link_gone` (410, also for expired or closed file requests), `rate_limited` (429 with `Retry-After`), `password_required` (401 without a `WWW-Authenticate` challenge, for a password-protected link), and `quarantined` (internal only, never sent). `unavailable` (503) exists since phase 1.

## Risks / Trade-offs

| Risk (register) | Mitigation in this change |
| --- | --- |
| Pyloros still under development | Adapter uses only `openapi/rebac.yaml` endpoints; contract tests run against a pinned Pyloros image in CI; the in-memory fake must pass the same contract suite |
| ReBAC call volume and latency on listings | `check_bulk` per page, 5 s decision cache, parent-readable shortcut, local `share_index`, Pyloros co-located in compose; perf budget test (1,000 children, p99 < 150 ms per page) in CI |
| Anonymous file-request abuse | Per-IP and per-token rate limits, size, count and total caps, content sniffing, quarantine until the ClamAV scan passes, expiry and close |
| Drive → folder bridge rejected by Pyloros | Resolved: `drive` declares all four permissions, as Pyloros requires; contract test (task 1.1) guards it against Pyloros upgrades |
| Deep trees exceed Pyloros' 16-hop check limit | 14-level nesting cap from phase 1; contract test at maximum depth via a drive group (16 hops) and org membership (15 hops); ask Pyloros for a configurable depth limit |
| Stale allow on other nodes after revocation | Decided 2026-12-03: cross-node invalidation ships in this phase. The writing node invalidates at once; other nodes drop affected entries within 2 s from `permission.*`, `file.moved` and `node.*` events over the `EventBus` this change adds (B4). The 5 s TTL is only a backstop if a wake-up is missed |
| Compensating rollback when Pyloros write fails | The outbox row is the source of truth for retries; an integration test kills Pyloros mid-grant and asserts no orphaned `share_index` row |
