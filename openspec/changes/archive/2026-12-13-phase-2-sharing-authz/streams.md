# Phase 2 (sharing and authorization): parallel work-stream plan

Written after phase 1 waves 1–4 merged (main `9f669eb`). It maps `tasks.md` onto waves and streams, the same way `phase-1-core-drive/streams.md` did, and records where the design no longer matches the code that phase 1 actually shipped.

## 0. Decisions taken before wave 1

W1-CORE writes these into `design.md` and the spec deltas. Every other stream treats them as fixed.

| # | Decision |
|---|---|
| B1 | **Keep the phase-1 `AuthzPort` as the use-case boundary.** It is already shaped for use cases (`node_access`, `nodes_access`, `drive_access`, `readable_drives`, taking a `RequestContext`, returning `Option<Access>`), and every phase-1 use case goes through `usecases::access` (A5, A15). D-2.1's trait becomes a lower-level port, **`RebacPort`** (`check`, `check_bulk` ≤ 100, `lookup_resources`, `write` ≤ 100 ops), implemented by the Pyloros adapter and by the in-memory model evaluator. A new `RebacAuthz` in `application` implements `AuthzPort` on top of `RebacPort`. The phase-1 Postgres `authz.rs` stays as the fallback for `authz.backend = "postgres"` (dev without Pyloros) until the phase-2 exit gate, then it is removed. |
| B2 | **`Access` gains `Comment`**, ordered `Read < Comment < Write < Manage`, matching the four ReBAC permissions. Roles map: viewer → Read, commenter → Comment, editor → Write, owner → Manage. Drive organizer → Manage, drive member → Read (D-2.2). |
| B3 | **Every node gets a `parent` tuple.** Create, upload commit, copy, restore and move write `parent` tuples through the relationship outbox, delivered synchronously (2 s) like grants, so a caller who creates a file in a shared folder can read it at once. On a Pyloros failure, these operations follow D-2.4: compensate and answer 503. A singleton `rebac_backfill` job writes tuples for phase-1 nodes and drives (organizer/member) and records progress, so existing data works after the upgrade. |
| B4 | **Phase 1 has no `EventBus` and no outbox.** D-2.5 and the risk table assume a "phase-1 `EventBus`". W1-CORE adds the `EventBus` port (Postgres `LISTEN/NOTIFY` wake-ups carrying the event `seq` only; receivers re-read events) and the `relationship_outbox` table. Phase 5 (SSE, webhooks) reuses the same bus. |
| B5 | **Groups.** Pyloros ReBAC subjects are `user`, `organization` or an object type, and tokens carry no group claims, so groups are ReBAC `group` objects that Rustdrive writes. Phase 2 adds a minimal admin API for them (`/v1/admin/groups`, create, add and remove member, delete; `drive.admin.groups` permission). Without it a group grant cannot be tested end to end. Owned by W3-SHARING. |
| B6 | **Pyloros in CI is gated on the `PYLOROS_READ_TOKEN` repository secret**, like the phase-1 web stack job, because the image is built from the private repo. PR CI without the secret runs the shared contract suite against the in-memory evaluator only. Jobs that need the pinned image (contract suite on the adapter, authz matrix against Pyloros, Playwright) skip with a notice. **The phase-2 exit gate (8.1, 8.2, 8.4) cannot pass until the secret exists.** |
| B7 | **The decision cache sits in `application` as a decorator** (`CachedRebac` over `RebacPort`) using `moka`, keyed `(tenant, subject, permission, object)`, TTL 5 s. It is invalidated locally on outbox delivery, and on other nodes by the `EventBus` (`permission.*`, `file.moved`, `node.*` events). Errors are never cached. `RebacError::Unavailable` maps to `AppError` `unavailable` → 503, never to a denial or an allow. |
| B8 | **Share links and file requests never call `RebacPort`** except for the creator's continued `manage` check (D-2.6). Tokens: 32 random bytes, base64url; Postgres stores SHA-256. Passwords: Argon2id (`argon2` crate, workspace dependency). Responses for unknown, expired and wrong-password tokens are constant-time relative to each other (5.4). |
| B9 | **Quarantine is a node column** (`quarantined boolean NOT NULL DEFAULT false`, partial index). Listings, the change feed, search (phase 3) and `node_access` treat quarantined nodes as nonexistent to everyone except the `virus_scan` job. |
| B10 | **ClamAV**: pinned `clamav/clamav` image in compose and CI with a pre-baked signature database (no `freshclam` at CI time). `VirusScanPort` has a fake that flags the EICAR string, so unit and integration tests do not need clamd. The real clamd adapter test runs in a dedicated CI job. |
| B11 | **A15 stays**: no `read` → 404; `read` but missing the needed permission → 403. It applies unchanged to share-link and file-request scoping (a link that cannot reach a node → 404). |
| B12 | **Migrations**: W1-CORE owns 0300–0349 and creates every phase-2 table (`permissions`, `share_index`, `relationship_outbox`, `share_links`, `file_requests`, `file_request_uploads`, `rebac_backfill_progress`, `nodes.quarantined`). Reserved ranges: W2-OUTBOX 0350–0359, W2-SCAN 0360–0369, W3-SHARING 0400–0419, W3-LINKS 0420–0439, W3-REQUESTS 0440–0459, W3-ENFORCE 0460–0469. |

## 1. Conventions (unchanged from phase 1 unless listed)

The phase-1 conventions hold: one port per file, fakes per port, `UnitOfWork`, `AppError` codes, contract-first route stubs with final DTOs in `api-types`, the generated `openapi/rustdrive.json`, sqlx offline cache, one CI workflow per concern, and `--no-ff` merges into `p2/wave-N`.

Additions:

| Topic | Rule |
|---|---|
| New error codes | `unavailable` (503, authz backend down), `last_owner` (409), `invalid_role_for_subject` (422), `link_gone` (410), `rate_limited` (429 with `Retry-After`), `quarantined` (internal only, never sent). W1-CORE adds all of them. |
| New ports | `RebacPort`, `EventBus`, `RelationshipOutbox`, `PermissionRepo`, `ShareIndex`, `ShareLinkRepo`, `FileRequestRepo`, `RateLimiter`, `VirusScanPort`. Each has one owning stream for its implementation. |
| Routes | One file per area: `routes/{permissions,links,share_public,file_requests,request_public,shared_with_me,admin_groups}.rs`. Public routes (`/v1/s/*`, `/v1/r/*`) use a `PublicToken` extractor, not `Authenticated`. |
| CI | New workflow `pyloros.yml` (W1-PYLOROS) for the Pyloros model check and the contract jobs, gated on the secret (B6). ClamAV gets a job in `ci.yml` (W2-SCAN). |
| Workspace deps | W1-CORE pre-declares `moka`, `argon2`, `subtle` (constant-time compare), `governor` or an in-house token bucket, and `infer` (content sniffing). |

## 2. Waves and streams

### Wave 1: contracts and the Pyloros model (3 streams)

**W1-CORE: domain, ports, schema, route stubs** (critical path)
- Tasks: 2.1, 2.2, 2.6; the schema parts of 4.1, 5.1 and 6.1; the decisions above written into `design.md`.
- Owns:
  - `crates/domain/**`: `Access::Comment`, `Role`, `Subject` (user, group, org), `ObjectRef`, `ShareLink`, `FileRequest`, the link subtree rule (pure function over ltree-style paths), and the new `EventKind`s (`permission.added|removed`, `link.created|revoked`, `file_request.*`).
  - `crates/application/src/{ports,fakes}/**` for every port in section 1, including the in-memory ReBAC evaluator (2.2), the `CachedRebac` skeleton, and the `RebacAuthz` skeleton.
  - `migrations/0300–0349`.
  - `crates/api-types/**` DTOs and the route stubs (501) for every phase-2 endpoint, plus the regenerated OpenAPI document.
  - `config.rs` sections (`authz.backend`, `authz.pyloros`, `authz.cache_ttl`, `links`, `file_requests`, `virus_scan`) with `docs/operations.md` rows.
- Verify: fake evaluator unit tests (inheritance, permission order, sibling isolation); cross-tenant subjects rejected before the port is called (2.6); `/v1/*` new stubs return 501; migrations apply twice cleanly; clippy, the dependency-direction script and `openspec validate --strict`.
- Risk: the `RebacPort` and `EventBus` signatures ripple into every later stream. Review them before merging.

**W1-PYLOROS: model, setup script, docs**
- Tasks: 1.1, 1.2, 1.3, 1.4.
- Owns `deploy/pyloros/**` (`rebac-model.json`, setup install and `--check`, role catalog), `docs/pyloros.md`, `.github/workflows/pyloros.yml`, and `tests/pyloros/` (model contract test: install accepted, organizer → drive → folder → file yields manage, a 16-hop org path at the 14-level cap answers 200, a `drive` without `write` is rejected with 422).
- Depends on nothing in Rust.
- Verify: the setup script is idempotent; `--check` fails after a manual edit; the contract test passes. **Needs the secret in CI, and Docker locally.**

**W1-WEB: public route shells**
- Tasks: the layout and routing part of 7.6 (`/s/[token]`, `/r/[token]`, `PublicApiClient` without a bearer token).
- Owns `web/src/routes/{s,r}/**` and `web/src/lib/api/public*`.
- Verify: `npm run check`, Vitest for `PublicApiClient` (no `Authorization` header is ever sent).

### Wave 2: adapters and infrastructure (6 streams, parallel)

| Stream | Tasks | Owns exclusively | Verify | Risks |
|---|---|---|---|---|
| **W2-REBAC** | 2.3, 2.4 | `crates/adapters/auth-pyloros/src/rebac/**`; the shared contract suite `application/src/rebac_contract.rs` (one test list, run on the fake and the adapter) | Identical test list passes on both; limits enforced client-side (100 bulk, 100 ops, 1,000 per page) | Pyloros under development: use only `openapi/rebac.yaml` endpoints at v0.1.0 |
| **W2-BUS-CACHE** | 2.5 | `postgres/src/event_bus.rs` (`LISTEN/NOTIFY`); `application/src/authz/cache.rs`; `wiring/authz.rs` | Revoke on the same node; revoke on another node (two API processes, denied within 2 s); Pyloros timeout → 503; errors are never cached | A missed NOTIFY after a reconnect: re-read from the last seen `seq` on reconnect |
| **W2-OUTBOX** | delivery half of 4.2, 3.4, B3 | `postgres/src/outbox.rs`; `application/src/outbox/**` (synchronous delivery with 2 s timeout, compensation hook, relay job); parent-tuple writes in tree, upload, copy and restore use cases; `rebac_backfill` job | Pyloros killed mid-grant leaves no orphan rows; a crashed delivery is retried in order; move rewrites one parent tuple; backfill is resumable | Touches phase-1 use cases (tree, upload): coordinate with W3-ENFORCE by owning only the tuple-writing lines |
| **W2-AUTHZ** | 3.5, 3.6 | `application/src/authz/rebac_authz.rs` (`AuthzPort` over `RebacPort`: `node_access` = highest permission granted, `nodes_access` = `check_bulk`, `readable_drives` = `lookup_resources`) | Phase-1 use-case tests pass unchanged with `RebacAuthz` over the fake; RBAC member vs guest; a denied download writes `authz.denied` with no content | Highest permission needs up to 4 checks: use `check_bulk` with 4 permissions in one call |
| **W2-SCAN** | 6.5 (port, adapter, job, compose) | `crates/adapters/clamav/**` (new crate, `VirusScanPort` via clamd INSTREAM); `deploy/compose.yaml` ClamAV service; the `virus_scan` job handler; ClamAV CI job | EICAR flagged; a clean stream passes; a scan of an encrypted blob streams decrypted bytes with bounded memory | Signature database size and CI time (B10) |
| **W2-CLIENT** | 7.1 | `crates/client/**` new methods; `web/src/lib/api/generated` | The client compiles against the stubs; `svelte-check` passes | — |

### Wave 3: features (5 streams, parallel; each owns its handler bodies)

| Stream | Tasks | Owns exclusively | Verify |
|---|---|---|---|
| **W3-ENFORCE** | 3.1, 3.2, 3.3, 3.7 | The access lines of phase-1 use cases switched to the permission table in the access-control spec; listing filter with the parent-readable shortcut and a stable cursor; change-feed filtering; `http/tests/authz_matrix.rs`; the perf budget test | Role × endpoint matrix (all roles, all phase 1–2 endpoints, 404 for unreadable); denied children across page boundaries; revoked-before-read; 1,000 children p99 < 150 ms per page |
| **W3-SHARING** | 4.2–4.7, B5 | `usecases/sharing/**`; `postgres/src/{permissions,share_index}.rs`; `routes/{permissions,shared_with_me,admin_groups}.rs`; `docs/api/sharing.md` | Grant, list (direct and inherited with source), change role, revoke; 503 leaves no rows; last owner → 409; invalid role for subject → 422; transfer ownership; shared-with-me for direct, group, org and revoked; events and audit |
| **W3-LINKS** | 5.2–5.6 | `usecases/links/**`; `postgres/src/share_links.rs`; `routes/{links,share_public}.rs`; `docs/api/share-links.md` | Browse inside and escape the subtree; one test per 410 rule; 429 on password attempts; timing tolerance test; token never returned by a read |
| **W3-REQUESTS** | 6.1–6.4, 6.6, 6.7 | `usecases/file_requests/**`; `postgres/src/file_requests.rs`; `routes/{file_requests,request_public}.rs`; `docs/api/file-requests.md` | Per-uploader subfolders and collision-safe names; one test per limit rule, including the disguised executable; burst → 429 with `Retry-After`; the token cannot list, read, overwrite or delete; EICAR never appears (fake scanner) |
| **W3-WEB** | 7.2–7.6 | `web/src/lib/{viewmodels,views}/{share*,link*,fileRequest*,sharedWithMe*,public*}` | Vitest view-model tests with fake services (409 state, copy-once token, live `permission.added`); Testing Library tests for the password prompt and client-side limits |

### Wave 4: integration and exit gate (1 stream)

- **W4-E2E**: tasks 7.7, 8.1–8.5.
- Owns `web/tests/e2e/sharing*`, `web/README.md` (sharing section), and `ROADMAP.md` (phase 2 marked done).
- Verify: the authz matrix against the pinned Pyloros image; the contract suite on both adapters; the perf budget; the Playwright flows (share a folder and open it as the grantee; a password link; an anonymous file-request upload visible after the scan); the full gate.
- Removes the phase-1 Postgres authz fallback (B1) once the matrix passes on Pyloros.

Critical path: W1-CORE → W2-REBAC + W2-OUTBOX → W3-SHARING → W4-E2E. Peak parallelism is about 6 agents in wave 2 and 5 in wave 3.

## 3. External prerequisites

| Item | Tasks | What is needed |
|---|---|---|
| `PYLOROS_READ_TOKEN` repository secret | 1.1, 2.3, 2.5 (cross-node test with the real adapter), 8.1, 8.2, 8.4; also phase-1 14.3 | Read access to `CyberdyneCorp/pyloros` so CI can build the pinned image (B6) |
| Docker Desktop (local) | 1.2, 1.4, 5.6, 6.7 | Currently hung; the compose-based doc examples cannot run locally until it is restarted |
| Pyloros v0.1.0 ReBAC API | 2.3 | Verified readable: `openapi/rebac.yaml` at the pinned tag has model, relationships (single and batch), check, check/bulk, lookup-resources, lookup-subjects and expand |
| ClamAV image | 6.5 | A pinned image with a signature database small enough for CI (B10) |

## 4. Design deltas found while planning

1. **`AuthzPort` already exists in a different shape** (phase 1, `ports/authz.rs`). D-2.1's trait would break every phase-1 use case. Resolved by B1.
2. **No `EventBus` and no outbox exist** in phase 1, though D-2.4, D-2.5 and the risk table assume them. Resolved by B4.
3. **D-2.4 covers moves but not creates.** Without a parent tuple, a new file in a shared folder is unreadable to the editor who created it. Resolved by B3, which also adds a backfill for phase-1 data.
4. **Group subjects have no source** (tokens carry no group claims). Resolved by B5, which adds scope: a minimal admin groups API.
5. **`Access` has no `Comment` level.** Resolved by B2.
6. **Quarantine** (D-2.7) needs a node flag that every read path honours. Resolved by B9.
7. **The exit gate depends on the CI secret** (B6). Phase 2 can be built and reviewed without it, but 8.1, 8.2 and 8.4 cannot be ticked.
