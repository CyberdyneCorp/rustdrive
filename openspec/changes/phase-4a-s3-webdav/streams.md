# Phase 4a (S3 and WebDAV): parallel work-stream plan

Written while phase 3 is being implemented (main `e07efb5`: phase-3 waves 1–2 merged, wave 3 and the exit gate open). Phase 4a starts once phase 3's exit gate has passed, at the same time as 4b (`phase-4b-mcp-cli`) and 4c (`phase-4c-tui`). It maps `tasks.md` onto waves and streams the way `phase-3-metadata-search/streams.md` did, records where the design no longer matches the code phases 1–3 shipped, and holds the **canonical phase-4 shared-file plan** (section 1.2) that 4b and 4c follow.

## 0. Decisions taken before wave 1

W1-CORE writes these into `design.md` (D-4a.6) and the spec deltas. Every other stream treats them as fixed.

| # | Decision |
|---|---|
| C1 | **Migrations**: phase 4a owns 0700–0749 (4b 0750–0779, 4c 0780–0799). W1-CORE owns 0700–0719 and creates every 4a table: `access_keys`, `bucket_aliases`, `dav_locks`, `s3_multipart_uploads`, `s3_multipart_parts`, and the `drives.slug` column (C6) with its backfill. Every table carries `tenant_id`; node references are `(tenant_id, node_id)` `ON DELETE CASCADE`, so purge needs no change. Reserved ranges: W2-CREDS 0720–0724, W2-S3-READ 0725–0729, W2-S3-WRITE 0730–0734, W2-DAV 0735–0739, W2-DAV-LOCKS 0740–0744, wave 3 0745–0749. |
| C2 | **Principal = `RequestContext`.** The design's "Principal" is the phase-1 `RequestContext`. A credential authenticates to `credentials::Principal { ctx: RequestContext, scope: CredentialScope }`: tenant and subject from the credential row; roles and permissions from a new `RoleDirectory` port (Pyloros role lookup with the service client's `roles:read` scope, cached 60 s per tenant and subject; an unreachable lookup is 503 / `ServiceUnavailable`, never "no roles", as for `role_claims_missing`); scopes `{read}` for a read-only credential, else `{read, write}`, never `share` or `admin`. `RoleDirectory` is held by the credential authenticator, not by `Services`, so no `Services` constructor changes. |
| C3 | **Ports.** New `Tx` accessors with `NotWired` defaults (W1-CORE restores `application/src/not_wired.rs` if phase-3 task 8.6 deleted it): `credentials` (`CredentialStore`), `bucket_aliases`, `dav_locks`, `s3_multipart`, `object_keys` (key-order listing, C7). `RoleDirectory` and `CredentialAuthenticator` (S3 secret lookup, Basic check, both answering a `Principal`) are plain ports. Task 5.2 removes the 4a defaults. |
| C4 | **Credential cache and revocation.** Each node caches verified credentials (key ID → `Principal`; for app passwords keyed by key ID and SHA-256 of the presented password, so a mount does not run Argon2id per request) for `access_keys.cache_seconds` (default 30). Revoking writes `access_key.revoked`; every node follows the `EventBus` like the decision-cache invalidation (decision B7, `authz/invalidation.rs`) and evicts the key, so the next request on any node is refused. |
| C5 | **Rate limits and `last_used_at`** use the phase-2 `RateLimiter` port (fixed windows in `rate_limits`, shared by every node), not a per-node `moka` bucket: action `credential.auth_failed`, keyed by key ID and by client IP (`client_ip.rs`, `api.trusted_proxies`), `access_keys.failed_auth_per_window` (default 10 per 5 minutes). Answers 429 (S3 `SlowDown`, WebDAV `429` with `Retry-After`). `last_used_at` is one `UPDATE … WHERE last_used_at IS NULL OR last_used_at < now() - interval '1 minute'`. |
| C6 | **Bucket names.** Drives have no slug today. `drives.slug`: unique per tenant, `[a-z0-9-]{3,63}`, derived from the name at creation (`-2`, `-3` on collision), never changed by a rename, backfilled by the migration; `personal` is reserved. The caller's own personal drive is the bucket `personal`; other users' personal drives are never buckets. A bucket alias (`bucket_aliases(tenant_id, name, node_id)`) shares the namespace (an alias equal to a slug is 409 `name_conflict`) and is S3 only. WebDAV uses the same slugs: `/dav/<slug>/<path>`. W1-CORE assigns slugs in `usecases/drives.rs` and the tenancy provisioner. |
| C7 | **Listing.** With `delimiter=/`, one folder's children page in key byte order. Without a delimiter, the subtree is walked depth-first with each folder sorted as `name/`, which is exactly lexicographic key order; the continuation token is the last key, signed with the phase-1 page-token key. Each page is confirmed with `AuthzPort::readable_nodes` (phase 2). A bucket is a readable drive or a readable alias folder and the ReBAC model has no exclusion, so the check almost never hides a node; it stays for revocations the page has not seen. |
| C8 | **Large bodies.** S3 PutObject and WebDAV PUT up to `upload.simple_max_bytes` go through `simple_upload`; larger or unknown-length bodies drive an internal resumable session fed 5 MiB chunks (decision A7) from the request stream, one 5 MiB buffer per request. No new upload machinery, so phase-5 hooks apply. |
| C9 | **Multipart is not a tus session.** S3 parts arrive in any order, in parallel, at any size, and can be resent; a tus session is sequential. Each part is encrypted on arrival under the multipart upload's random DEK (wrapped by the tenant KEK in `s3_multipart_uploads`) and staged as its own object, recorded in `s3_multipart_parts (upload, part_number, size, etag, staging_key)`. CompleteMultipartUpload streams the named parts in order through C8's internal resumable session, so commit, versions, events and audit are the normal ones; Complete takes time proportional to the size (s3s sends keep-alive whitespace). Abort and the `s3.multipart_expiry` job (default 168 h) delete staged parts. |
| C10 | **ETag** = quoted hex of SHA-256(version ID ‖ blob ID), for single and multipart objects alike. s3-tests that expect an MD5 ETag or a `-N` multipart suffix are listed in `tests/s3/EXCLUDED.md` with that reason. |
| C11 | **Protocol namespaces.** `MetadataWriter` gains `Protocol(Protocol::S3 \| Protocol::Dav)`. `s3.*` is writable only by `Protocol(S3)`, `dav.*` only by `Protocol(Dav)`; `User` (REST, MCP) gets 403. Everyone with `read` reads them. W1-CORE changes `domain/src/metadata.rs`; 4b's `set_metadata` refusal of `s3.*` and `dav.*` relies on it. |
| C12 | **WebDAV Basic.** Rustdrive stores no e-mail addresses, so the Basic username is the app password's login, its key ID, shown with the password at creation; the password is checked with Argon2id (cached per C4). The Pyloros account password and OAuth tokens are never accepted: nothing is sent to Pyloros. Spec delta updated. |
| C13 | **TLS only.** Rustdrive listeners speak plain HTTP behind the TLS proxy. The `dav` role accepts a request only when it arrives from an `api.trusted_proxies` peer with `X-Forwarded-Proto: https`, or when `dav.allow_insecure_http = true` (development only, warned at startup; env `RUSTDRIVE_DAV__ALLOW_INSECURE_HTTP`, replacing the design's `RUSTDRIVE_DEV_INSECURE_DAV`). Otherwise it answers 403 before parsing credentials. CI litmus runs with the dev flag; a test proves production mode refuses plain HTTP. |
| C14 | **Locks in the write use cases.** W1-CORE adds `locks::ensure_writable(tx, ctx, node)` to upload commit, rename and move, trash, permanent delete, version restore and `dav.props` writes: an unexpired lock on the node, or a depth-infinity lock on an ancestor, held by another subject is 423 `locked`. The lock owner passes on REST and MCP (they cannot send an `If` header); WebDAV clients must still present the token, which the `DavLockSystem` checks at the interface. Expired rows are ignored when read and deleted by a worker singleton `dav.lock_sweep` (phase 7's GC does not exist yet). |
| C15 | **Errors and events.** New `ErrorCode::Locked` (423). New `EventKind`s, all `Hidden` and audited: `access_key.created`, `access_key.revoked`, `bucket_alias.created`, `bucket_alias.deleted`. Scope and ReBAC denials on S3 and WebDAV write the existing `authz.denied`. |
| C16 | **REST.** `POST /v1/access-keys` (`rustdrive:write`, non-guest; `kind` `s3` or `webdav`, `label`, optional `readOnly`, `rootId`, `expiresAt`; the root must be readable, else 403), `GET /v1/access-keys` (the caller's own, never secrets), `DELETE /v1/access-keys/{id}` (owner, or a tenant admin with `rustdrive:admin`; anyone else 404). `GET`/`POST /v1/admin/bucket-aliases`, `DELETE /v1/admin/bucket-aliases/{name}` (`rustdrive:admin` and the admin role). Key IDs are `RDK` + 17 base32 characters, S3 secrets 40 characters, app passwords 32 base32 characters. |
| C17 | **Shared contracts in the S3 and WebDAV crates.** W1-CORE writes `usecases/object_paths/**` (bucket or `/dav/<slug>` → root node, path → node or parent and name via `find_child`, credential-scope check, readability) used by both protocols; the full `impl S3` delegating every supported operation to per-area module functions that answer `NotImplemented`; and the dav-server handler wiring with `DavFileSystem` and `DavLockSystem` stubs. Streams fill module bodies only. |
| C18 | **Config** lives in new files `config/{s3,dav,access_keys}.rs` (`s3.listen`, `s3.region` = `us-east-1`, `s3.multipart_expiry_hours` = 168; `dav.listen`, `dav.allow_insecure_http`, `dav.max_lock_seconds` = 3600; `access_keys.cache_seconds`, `access_keys.failed_auth_per_window`, `access_keys.failed_auth_window_seconds`); `config.rs` only gains the three fields, the `mod` lines and their `validate_for` arms. |

## 1. Conventions and file ownership

### 1.1 Within phase 4a

The phase 1–3 conventions hold: one port per file, fakes per port, `UnitOfWork`, `AppError` codes, contract-first route stubs (501) with final DTOs in `api-types`, the generated `openapi/rustdrive.json`, the sqlx offline cache, one CI workflow per concern, clippy cognitive complexity ≤ 15, and `--no-ff` merges into `p4a/wave-N`. Stream branches are `p4a/wN-<key>` (for example `p4a/w2-s3-write`).

| Topic | Rule |
|---|---|
| New crates | `crates/interfaces/s3` (`rustdrive-s3`, on `s3s`) and `crates/interfaces/webdav` (`rustdrive-webdav`, on `dav-server`). Both depend on `application` and `domain` only (the dependency-direction script gains both). |
| Ports | `CredentialStore`, `BucketAliasRepo`, `DavLockRepo`, `MultipartRepo`, `ObjectKeyIndex`, `RoleDirectory`, `CredentialAuthenticator`: each with one owning stream for its implementation. |
| Application | `application/src/credentials/{mod,scope}.rs` (W1-CORE: types, `CredentialScope` checks, traits); `credentials/{authenticator,cache,secrets,revocation}.rs` (W2-CREDS). Use-case folders: `usecases/{access_keys,bucket_aliases,object_paths,s3_multipart,dav_locks}/**`. |
| S3 crate | `src/{lib,service}.rs` (W1-CORE); `src/{auth,buckets,list,read}.rs` (W2-S3-READ); `src/{write,multipart,tagging,unsupported}.rs` (W2-S3-WRITE). |
| WebDAV crate | `src/{lib,handler}.rs` (W1-CORE); `src/{auth,tls,fs,props}.rs` (W2-DAV); `src/locks.rs` (W2-DAV-LOCKS). |
| Postgres | One file per port: `postgres/src/{credentials,bucket_aliases,dav_locks,s3_multipart,object_keys}.rs`. |
| Binary | `bin/rustdrive/src/protocols.rs` (`run_s3`, `run_dav`, W1-CORE) and `wiring/credentials.rs` (W1-CORE placeholder, W2-CREDS fills). |
| CI | New `.github/workflows/compat.yml` (s3-tests subset, rclone/aws-cli/mc, litmus; W3-GATE). `ci.yml` is not edited. |
| Web | `web/src/lib/{models,viewmodels,views}/accessKeys/**`, `web/src/routes/settings/access-keys/**`; only W2-WEB edits `di.ts` and the navigation in `views/AppShell.svelte`. |

### 1.2 Phase-4 shared files (canonical for 4a, 4b and 4c)

4a, 4b and 4c run in parallel. Only their **W1-CORE** streams edit the files below, each with append-only hunks; after the three W1-CORE pull requests merge, the files are frozen for phase 4 except where the last column says otherwise.

| Shared file | 4a W1-CORE | 4b W1-CORE | 4c W1-CORE | Later edits |
|---|---|---|---|---|
| `Cargo.toml` (members, `[workspace.dependencies]`) | members `crates/interfaces/{s3,webdav}`; deps `s3s`, `dav-server` | member `crates/interfaces/mcp`; deps `rmcp`, `keyring`, `indicatif`, `schemars` | member `crates/tui` (Termite stays in `crates/tui/Cargo.toml`, D-4c.2) | none |
| `Cargo.lock`, `.sqlx/` | regenerated | regenerated | regenerated | each stream regenerates its own queries |
| `crates/bin/rustdrive/Cargo.toml` | deps `rustdrive-s3`, `rustdrive-webdav` | deps `rustdrive-mcp`, `rustdrive-cli` | optional `rustdrive-tui`, feature `tui` | none |
| `crates/bin/rustdrive/src/main.rs` | — | `ClientCommand` flattened into `Command` (4b C11) | `#[cfg(feature = "tui")] Tui` variant | none |
| `crates/bin/rustdrive/src/{roles,runtime}.rs` | `S3`, `Dav` available; two `start_roles` arms | `Mcp` available; one arm | — | none |
| `crates/bin/rustdrive/src/config.rs` | fields `s3`, `dav`, `access_keys` + `mod` lines | field `mcp`, `identity.cli_client_id` | — | none (sections live in `config/<area>.rs`, owned by their change) |
| `crates/bin/rustdrive/src/wiring/{mod,jobs}.rs` | `pub mod credentials;`; job kinds `s3.multipart_expiry`, singleton `dav.lock_sweep` | `pub mod mcp;` | — | none |
| `crates/domain/src/event.rs` | `access_key.*`, `bucket_alias.*` | `mcp.tool_denied` | — | none |
| `crates/domain/src/{metadata,access}.rs` | `MetadataWriter::Protocol` (C11) | `Scope::Share` (4b C4) | — | none |
| `crates/application/src/{error,uow,lib}.rs`, `ports/mod.rs`, `fakes/mod.rs`, `postgres/src/{lib,tx}.rs` | 4a ports, `ErrorCode::Locked` | — | — | 4a task 5.2 removes the 4a `NotWired` defaults |
| `crates/interfaces/http/src/{routes/mod.rs,openapi.rs,error.rs,lib.rs}`, `crates/api-types/src/lib.rs` | access-keys and bucket-alias stubs; `locked` → 423 | `GET /v1/me`; `/.well-known/oauth-protected-resource` on the api router | — | none |
| `openapi/rustdrive.json`, `web/src/lib/api/generated/**` | regenerated | regenerated | — | regenerated, never hand-merged |
| `crates/client/src/lib.rs` | `mod access_keys;` | `mod me; pub mod auth; pub mod resume; pub mod follow;` | — | none |
| `docs/operations.md` | rows for `s3.*`, `dav.*`, `access_keys.*` | rows for `mcp.*`, `identity.cli_client_id` | — | none |
| `scripts/check_dependency_direction.py` | `rustdrive-s3`, `rustdrive-webdav` | `rustdrive-mcp`, and `rustdrive-cli` → `rustdrive-client` only | `rustdrive-tui` → `rustdrive-client` only | none |
| `ROADMAP.md` | — | — | — | each exit gate marks its own row; 4c ticks the Termite follow-up |

Merge rules:

1. Preferred order **4a W1-CORE → 4b W1-CORE → 4c W1-CORE**. A W1-CORE that is ready first may merge first; the next rebases. Conflicts are adjacent append-only hunks; generated files (`Cargo.lock`, `.sqlx/`, `openapi/rustdrive.json`, the web generated client) are regenerated after the rebase, never merged by hand.
2. Hard cross-change dependencies: **4a W1-CORE merges before 4b wave 2 starts** (4b's `set_metadata` relies on C11), and **4b W1-CORE and W1-CLIENT merge before 4c wave 2 starts** (the TUI's login, transfers, activity feed and admin gating use 4b's client auth, resume cache, follower and `/v1/me`).
3. Migrations never collide: 4a 0700–0749, 4b 0750–0779, 4c 0780–0799, all above phase 3's 0500–0649. Phase 4 adds tables only; no phase-4 migration alters a table another phase-4 change touches.
4. CI: each change adds its own workflow file (`compat.yml`, `cli.yml`, `tui.yml`); none edits `ci.yml`.

## 2. Waves and streams

### Wave 1: contracts (1 stream)

**W1-CORE: schema, ports, crates, route stubs, shared files** (critical path; branch `p4a/w1-core`)
- Tasks: 1.1, 1.2; the schema parts of 2.5 and 3.4; the decisions above written into `design.md`; the phase-4a rows of section 1.2.
- Owns:
  - `migrations/0700–0719` (C1, C6).
  - `crates/domain/**` additions: `CredentialKind`, `KeyId` and secret formats (C16), `Protocol` and the write rule (C11), `LockScope`, `LockDepth`, `LockToken`, drive slug rules (C6), the new `EventKind`s (C15).
  - `crates/application/src/{ports,fakes}/**` for every port in section 1.1; the `Tx` accessors with `NotWired` defaults; `credentials/{mod,scope}.rs` (`CredentialScope` read-only and root checks, unit-tested); `usecases/object_paths/**` (C17); `usecases/{access_keys,bucket_aliases,s3_multipart,dav_locks}/mod.rs` placeholders; `locks::ensure_writable` calls in `usecases/{upload/commit,tree/update,tree/trash,tree/delete,versions/restore,metadata/write}.rs` (C14, fakes answer unlocked); slug assignment in `usecases/{drives,tenancy}.rs`; `ErrorCode::Locked`.
  - `crates/interfaces/{s3,webdav}/**` skeletons (C17) with every module file present.
  - `crates/api-types/**` DTOs and route stubs (501) for `/v1/access-keys` and `/v1/admin/bucket-aliases`; `http/src/error.rs` (`locked` → 423); the regenerated OpenAPI document; `crates/client/src/access_keys.rs`; `web/src/lib/api/generated`.
  - Binary: `protocols.rs`, `wiring/credentials.rs` placeholder (503), `config/{s3,dav,access_keys}.rs`, the 4a hunks of section 1.2, `docs/operations.md` rows.
- Verify: migrations apply twice cleanly and the slug backfill gives every existing drive a unique slug (1.1); `cargo sqlx prepare --check`; fakes pass the `CredentialStore` port tests for create, list, revoke and expiry (1.2); `CredentialScope` and `MetadataWriter::Protocol` unit tests; existing upload, tree and version tests still pass with the lock calls on fakes; new `/v1/*` stubs return 501; `rustdrive serve --role s3,dav` starts and answers `NotImplemented`; clippy, the dependency-direction script, `openspec validate --strict`.
- Risk: `object_paths` and the `Principal` shape are used by four streams. Review them before merging. `s3s` and `dav-server` must build on the pinned toolchain and hyper 1; pin versions in this PR.

### Wave 2: features (6 streams, parallel)

| Stream | Branch | Tasks | Owns exclusively | Verify | Risks |
|---|---|---|---|---|---|
| **W2-CREDS** | `p4a/w2-creds` | 1.3, 1.4, 1.5, 1.6, 1.7 | `postgres/src/credentials.rs` (KEK sealing through `Kms::wrap`, Argon2id); `usecases/access_keys/**`; `application/src/credentials/{authenticator,cache,secrets,revocation}.rs`; `adapters/auth-pyloros/src/roles.rs` (`RoleDirectory`); `wiring/credentials.rs`; `routes/access_keys.rs`; `docs/access-keys.md`, `scripts/smoke/access-keys.sh` and its line in `scripts/smoke/run.sh`; migrations 0720–0724 | Secret column never holds plaintext (1.3); create shows the secret once, list has none, guest 403, unreadable root 403, cross-user revoke 404 (1.4); two in-process nodes on one database: a key revoked on A fails on B on the next request (1.5); one-minute throttle and 429 after N failures (1.6); documented curl examples in the smoke job (1.7) | The Pyloros role-lookup endpoint (section 3); without it C2 needs the fallback in section 4 |
| **W2-S3-READ** | `p4a/w2-s3-read` | 2.1, 2.2, 2.3 | `s3/src/{auth,buckets,list,read}.rs`; `postgres/src/{bucket_aliases,object_keys}.rs`; `usecases/bucket_aliases/**`; `routes/bucket_aliases.rs`; migrations 0725–0729 (key-order index) | ListBuckets for a valid key, 403 `AccessDenied` anonymous, `SignatureDoesNotMatch` (2.1); common prefixes, flat listing in key order across `a.txt`/`a/b`, hidden unreadable and trashed nodes, continuation tokens, alias resolution (2.2); ranged reads across 1 MiB segment boundaries, conditional headers, denied read 403 and `authz.denied` (2.3) | Tests use the fake `CredentialAuthenticator` until W2-CREDS merges |
| **W2-S3-WRITE** | `p4a/w2-s3-write` | 2.4, 2.5, 2.6, 2.7 | `s3/src/{write,multipart,tagging,unsupported}.rs`; `usecases/s3_multipart/**` (incl. the expiry job body); `postgres/src/s3_multipart.rs`; migrations 0730–0734 | Put/Copy/Delete events, versions and audit equal to a REST upload; copy reuses the blob (2.4); parts out of order through two in-process nodes, a resent part, abort leaves no node, version or staged object, expiry job (2.5); tags and `x-amz-meta-*` round-trip via `GET /v1/files/{id}/metadata/s3.tags`, REST `PUT` on `s3.tags` 403 (2.6); PutBucketPolicy and PutObjectLockConfiguration 501 (2.7) | Longest stream (C9). Complete on a multi-GiB object must stream, not buffer |
| **W2-DAV** | `p4a/w2-dav` | 3.1, 3.2, 3.3 | `webdav/src/{auth,tls,fs,props}.rs` | PROPFIND on `/dav/` lists readable drives, wrong/revoked password 401 with `WWW-Authenticate: Basic`, plain HTTP 403 in production mode (3.1); PUT-over-existing new version, MOVE keeps the ID, read-only writes 403, Range GET (3.2); `Depth: infinity` → `propfind-finite-depth`, PROPPATCH/PROPFIND round-trip via `dav.props` (3.3) | dav-server's `DavFileSystem` is path-based: every call resolves through `object_paths`, so cache nothing across requests |
| **W2-DAV-LOCKS** | `p4a/w2-dav-locks` | 3.4 | `webdav/src/locks.rs` (`DavLockSystem`); `postgres/src/dav_locks.rs` (incl. `ensure_writable`'s query); `usecases/dav_locks/**` (incl. `dav.lock_sweep`); migrations 0740–0744 | Lock on node 1 → 423 on node 2 (two in-process nodes); expiry; foreign UNLOCK 403; a REST `PATCH` on a file locked by another user is 423 and by the owner passes (C14) | `If` header parsing is dav-server's; the token check must use the shared table, never dav-server's in-memory lock system |
| **W2-WEB** | `p4a/w2-web` | 4.1, 4.2, 4.3 | `web/src/lib/models/accessKeys/**` (`AccessKeysService`); `web/src/lib/{viewmodels,views}/accessKeys/**`; `web/src/routes/settings/access-keys/**`; `web/src/lib/di.ts`; the Settings link in `views/AppShell.svelte` | `svelte-check` (4.1); Vitest with a fake service: guest mode, secret cleared on close, revoke flow (4.2); Testing Library create and revoke, folder picker offers only readable folders (4.3) | Against the generated client from W1-CORE; the HTTP calls answer 501 until W2-CREDS merges, so tests use the fake |

### Wave 3: client compatibility and exit gate (2 streams)

| Stream | Branch | Tasks | Owns exclusively | Verify |
|---|---|---|---|---|
| **W3-CLIENTS** | `p4a/w3-clients` | 2.8, 2.10, 3.6 | `s3/tests/scope_matrix.rs` and fixes in `application/src/credentials/scope.rs`; `docs/s3.md`; `docs/webdav.md` | Denial matrix (every S3 operation × read-only, folder root, both, none) and the WebDAV equivalents (2.8); the documented rclone config mounts the compose stack (2.10); the manual Finder, Explorer, davfs2 and rclone checklist run once, result in the PR (3.6) |
| **W3-GATE** | `p4a/w3-gate` | 2.9, 3.5, 4.4, 5.1, 5.2 | `.github/workflows/compat.yml`; `tests/s3/**` (curated s3-tests list, `EXCLUDED.md`, rclone/aws-cli/mc scripts); `tests/webdav/**` (litmus runner); `web/tests/e2e/access-keys*`; conformance fixes in `crates/interfaces/{s3,webdav}/src/**`; removal of the 4a `NotWired` defaults; `ROADMAP.md` (4a row) | s3-tests subset and rclone/aws-cli/mc green (2.9); litmus basic, copymove, props, locks green (3.5); Playwright: create key, aws-cli lists, revoke, next call fails, secret in no browser storage (4.4); the exit gate (5.1); full suite, clippy, web tests, `openspec validate --all --strict`, and the workspace builds without the 4a defaults (5.2) |

W3-GATE starts with the harnesses while W3-CLIENTS runs, and merges last.

Critical path: W1-CORE → W2-S3-WRITE (multipart, C9) and W2-CREDS (real authentication for the compose runs) → W3-GATE. W2-DAV → W2-DAV-LOCKS has no merge order (separate files) but litmus needs both. Peak parallelism is 6 agents in wave 2; across phase 4, wave 2 of 4a, 4b and 4c together is 6 + 4 + 3 = 13.

## 3. External prerequisites

| Item | Tasks | What is needed |
|---|---|---|
| Phase-3 exit gate | all | Metadata use cases with `MetadataWriter`, phase-3 task 8.6 (the `NotWired` file state that C3 relies on) |
| Pyloros role lookup | 1.5 | The endpoint that answers a user's roles and permissions in an organization for the `rustdrive-service` client (`roles:read`, already granted by `deploy/pyloros/setup.py`). Confirmed in the pinned Pyloros source (v0.1.0, 7b0b5ff): `GET /api/v1/clients/me/users/{user_id}/roles` with a `roles:read` service token answers the user's roles for that client (BDD scenario "A granted role reaches the token and the client's reads until it is withdrawn"), and a withdrawn role disappears from it at once. The fallback in section 4, item 2 is not needed |
| `PYLOROS_READ_TOKEN` | 1.5 (live variant) | As in phases 2–3; without it the live role-lookup test skips |
| ceph/s3-tests | 2.9 | A pinned commit, Python 3 in CI, and the curated list; `compat.yml` runs it against `rustdrive serve --role api,worker,s3` on the runner |
| litmus, rclone, aws-cli, mc | 2.9, 3.5, 4.4 | Pinned versions installed in `compat.yml` (litmus built from a pinned tarball) |
| Desktop clients | 3.6 | One macOS (Finder) and one Windows (Explorer) machine for the manual checklist, plus Linux with davfs2 |
| Docker Desktop (local) | 1.7, 2.10, 3.6, 4.4 | The compose stack for docs examples and Playwright |

## 4. Design deltas found while planning

1. **"Principal" does not exist**; the phase-1 type is `RequestContext`, and nothing supplies roles without a token. Resolved by C2 (`RoleDirectory`).
2. **Pyloros role lookup is unconfirmed.** If the pinned Pyloros has no such endpoint, W2-CREDS falls back to a roles snapshot: the authenticator records the caller's roles and permissions in a `tenant_user_roles` table (migration 0720) on every token-authenticated request, and credentials read it (stale until the user's next sign-in). This is an open question for the user.
3. **D-4a.2 mapped multipart onto the tus session**, which is sequential with 5 MiB-aligned chunks (decision A7); S3 parts are parallel, unordered and resendable. Resolved by C9.
4. **D-4a.2 resolved buckets by "drive slug"**; drives have no slug. Resolved by C6.
5. **D-4a.2 named `ListChildren` / `ListByPrefix` / `check/bulk`.** There is no prefix listing; phase 2's check is `AuthzPort::readable_nodes`. Resolved by C7 (`ObjectKeyIndex`).
6. **D-4a.3 left expired-lock deletion to phase 7's GC** and made locks a write precondition without saying how REST passes a token. Resolved by C14.
7. **D-4a.3 used `RUSTDRIVE_DEV_INSECURE_DAV`**; configuration is figment (`RUSTDRIVE_<SECTION>__<KEY>`), and the listeners have no TLS. Resolved by C13.
8. **D-4a.4 used a per-node `moka` bucket**; phase 2 shipped the shared `RateLimiter`. Resolved by C5.
9. **The webdav spec authenticated with "email or username"**; Rustdrive stores neither. Resolved by C12 (spec delta updated).
10. **The phase-3 write rule lets `User` write `s3.*` and `dav.*`**, while 4b's spec refuses them. Resolved by C11 (s3-api and webdav-api spec deltas updated).
