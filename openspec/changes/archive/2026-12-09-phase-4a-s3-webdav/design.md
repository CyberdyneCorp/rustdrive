# Design: Phase 4a — S3-compatible API and WebDAV

## Context

By the start of phase 4, phases 1–3 provide the application core: tree, uploads (tus + simple), streamed and decrypted downloads, versions, trash, ReBAC checks, metadata namespaces, events and the audit log. S3 and WebDAV are two more **interfaces** (D1) over that core. They must not reach PostgreSQL, RustFS, the KMS or Pyloros on their own. Both run as roles of the single binary (D4): `--role s3` and `--role dav`. Either can run on the same node as `api` or on its own nodes.

## Goals / Non-Goals

**Goals:**
- An S3 and a WebDAV surface that reuse the existing use cases unchanged, so encryption (D8), versions, events (D9) and audit apply automatically.
- Credentials that aren't OAuth tokens, but still resolve to a Pyloros identity, with every request going through ReBAC.
- Client compatibility proven in CI (s3-tests subset, rclone/aws-cli/mc, litmus).

**Non-Goals:**
- Presigned RustFS URLs for private objects (D8), bucket policies/ACLs, object lock, lifecycle, replication. Query-string SigV4 through the gateway is accepted as another form of the access key's signature (`s3-api` spec); a canned ACL other than `private` is refused with 501.
- WebDAV Class 3, CalDAV/CardDAV.
- Hooks on these paths. They come for free in phase 5 through the shared upload use case.

## Decisions

### D-4a.1 Credentials are a Rustdrive concept behind `CredentialStore` (D1, D5)
- New port `CredentialStore` in `application` (create, list, revoke, find by key ID, touch last-used); adapter in `adapters/postgres` on the `access_keys` table.
- S3 secrets must stay recoverable, because SigV4 verification needs the secret to recompute the HMAC. They are sealed with the tenant KEK through `Kms` (D8) and kept as ciphertext in `access_keys.secret`. WebDAV app passwords are only compared, so they are stored as Argon2id hashes.
- An authenticated credential produces the same `RequestContext` that a JWT produces in phase 1 (user ID, tenant, roles from a cached Pyloros role lookup through `RoleDirectory`), plus a `CredentialScope { read_only, root_node_id }` (D-4a.6 C2). Use cases take the `Principal`, so ReBAC through `AuthzPort` runs unchanged. The scope is checked first, as a cheap pre-filter, and can only narrow access.
- `last_used_at` is written at most once per minute per credential, to avoid a write per request.
- Revocation: an `access_key.revoked` event is written (D9). Each node keeps a short-TTL credential cache, and the `LISTEN/NOTIFY` wake-up from phase 1 evicts the entry, the way the phase-2 decision cache is invalidated, so revocation takes effect on the next request everywhere (D-4a.6 C4).

### D-4a.2 S3 facade on s3s (D2)
- `crates/interfaces/s3` implements the s3s `S3` trait. Each operation is a thin translation to an application use case: `ListObjectsV2` → `ListChildren` / `ListByPrefix`, `PutObject` → `UploadFile`, `CopyObject` → `CopyNode`, `DeleteObject` → `TrashNode`.
- s3s does the protocol parsing and SigV4 verification. It calls our `S3Auth` implementation, which looks up the secret through `CredentialStore`.
- Bucket resolution: drive slug → drive (`drives.slug`, added by this change; the caller's personal drive is `personal`, D-4a.6 C6). Bucket aliases live in a small `bucket_aliases(tenant_id, name, node_id)` table, managed by admins via REST. Key → node goes through an ltree path lookup (the phase-1 index).
- Listing pages a folder's children from Postgres, then filters them with `AuthzPort::readable_nodes` per page (phase-2 pattern), so the p99 listing budget still holds. A flat `prefix` without a delimiter walks the subtree depth-first with folders sorted as `name/`, which is key order (D-4a.6 C7).
- Multipart: S3 parts arrive in any order, in parallel and resendable, so each part is encrypted on arrival and staged as its own object, recorded in `s3_multipart_parts`; any node accepts any part. `CompleteMultipartUpload` streams the parts in order through an internal resumable-upload session (phase 1), which runs the normal commit transaction. A worker job aborts uploads older than the configured expiry (default 7 days) (D-4a.6 C9).
- ETag = a hash of the version ID and blob locator. It is stable per version and reveals no plaintext hash.
- Unsupported operations return `NotImplemented` by default from the s3s trait.

### D-4a.3 WebDAV facade on dav-server (D1)
- `crates/interfaces/webdav` implements dav-server's `DavFileSystem` over the application core. The write path buffers nothing: PUT streams into `UploadFile` with backpressure.
- Locks: implement `DavLockSystem` over a `dav_locks(tenant_id, token, node_id, owner_id, scope, depth, expires_at)` table. Expiry is enforced at read time, and a worker singleton (`dav.lock_sweep`) deletes expired rows. Lock checks are part of the write use-case precondition, so a REST write by anyone but the lock owner also sees the DAV lock (`423`) (D-4a.6 C14).
- Dead properties: PROPPATCH writes the `dav.props` namespace through the phase-3 metadata use case, keyed by `{ns}local`.
- `Depth: infinity` is refused, to bound PROPFIND cost.
- Basic auth over TLS: the username is the app password's key ID (D-4a.6 C12), and a request counts as TLS when a trusted proxy forwards `X-Forwarded-Proto: https`. Development mode allows HTTP only when `dav.allow_insecure_http` is set (`RUSTDRIVE_DAV__ALLOW_INSECURE_HTTP=true`), and the node logs a warning at startup (D-4a.6 C13).

### D-4a.4 Rate limiting
A fixed window per (credential key ID) and per (client IP) for failed authentications, through the phase-2 `RateLimiter` port, so every node shares the count (D-4a.6 C5). A limited request gets `429` / `SlowDown`.

### D-4a.5 Web settings screen (D11)
`AccessKeysVM.svelte.ts` holds the list, the create form state and the one-time secret, and is injected with the generated `AccessKeysService`. The view only binds. The secret lives only in the view-model state, which is cleared when the dialog closes.

### D-4a.6 Decisions taken before wave 1 (C1–C18)

Phases 1–3 shipped code that D-4a.1 to D-4a.5 did not assume: `RequestContext` instead of a `Principal`, roles only from token claims, `AuthzPort::readable_nodes` instead of `check/bulk`, sequential tus sessions with 5 MiB chunks (A7), drives without slugs, the shared `RateLimiter`, figment configuration, and phase 3's `MetadataWriter` rule. These decisions, recorded in [streams.md](streams.md) section 0, settle the differences; every stream treats them as fixed. Where this table refines D-4a.1 to D-4a.5, this table wins.

| # | Decision |
| --- | --- |
| C1 | Migrations 0700–0749 belong to 4a (4b 0750–0779, 4c 0780–0799). 0700–0719 create `access_keys`, `bucket_aliases`, `dav_locks`, `s3_multipart_uploads`, `s3_multipart_parts` and `drives.slug`, each keyed by `tenant_id`, node references `ON DELETE CASCADE`; later streams use the reserved sub-ranges of streams.md |
| C2 | A credential authenticates to a `RequestContext` plus a `CredentialScope`: tenant and subject from the credential; roles and permissions from a `RoleDirectory` port (Pyloros role lookup with the service client's `roles:read`, cached 60 s; unreachable is 503, never "no roles"); scopes `rustdrive:read`, plus `rustdrive:write` unless read-only; never `share` or `admin` |
| C3 | New `Tx` accessors `credentials`, `bucket_aliases`, `dav_locks`, `s3_multipart`, `object_keys` with `NotWired` defaults until their streams land; task 5.2 removes them. `RoleDirectory` and `CredentialAuthenticator` are held by the credential authenticator, not by `Services` |
| C4 | Each node caches verified credentials for `access_keys.cache_seconds` (app passwords keyed by key ID and the password's SHA-256, so Argon2id runs once per cache period). `access_key.revoked` evicts the entry on every node through the `EventBus`, as the decision cache is invalidated |
| C5 | Failed authentications count in the phase-2 `RateLimiter` (action `credential.auth_failed`, by key ID and by client IP). s3s compares S3 signatures itself, so the gateway reports each `SignatureDoesNotMatch` through `CredentialAuthenticator::s3_signature_failed`. `last_used_at` is written by one conditional `UPDATE` at most once a minute |
| C6 | `drives.slug`: unique per tenant, `[a-z0-9-]{3,63}`, derived from the name at creation, never changed by a rename, backfilled. The caller's own personal drive is bucket `personal`; other personal drives are never buckets. Aliases share the bucket namespace and are S3 only: an alias equal to a slug is 409 `name_conflict`, and a new drive's slug skips alias names. WebDAV paths are `/dav/<slug>/<path>` |
| C7 | Delimiter listings page one folder in key byte order; flat listings walk the subtree depth-first with folders sorted as `name/` (lexicographic key order). Continuation tokens are signed last keys. Each page is confirmed with `AuthzPort::readable_nodes` |
| C8 | S3 PutObject and WebDAV PUT up to `upload.simple_max_bytes` use the simple upload; larger or unknown-length bodies drive an internal resumable session in 5 MiB chunks. No new upload machinery |
| C9 | Multipart parts are encrypted under the upload's random DEK on arrival and staged one object per part (`s3_multipart_parts`). Complete streams them in part order through an internal resumable session, so commit, versions, events and audit are the normal ones. Abort and the `s3.multipart_expiry` worker singleton delete staged parts |
| C10 | The S3 ETag is the quoted hex SHA-256 of version ID and blob ID, for single and multipart objects. s3-tests expecting MD5 ETags are excluded with that reason |
| C11 | `MetadataWriter::Protocol(S3 \| Dav)`: `s3.*` is written only through S3, `dav.*` only through WebDAV; REST and MCP callers (`User`) get 403 |
| C12 | The WebDAV Basic username is the app password's key ID, shown with the password at creation (Rustdrive stores no e-mail addresses); account passwords and OAuth tokens are never accepted |
| C13 | The `dav` role accepts only requests forwarded by an `api.trusted_proxies` peer with `X-Forwarded-Proto: https`, unless `dav.allow_insecure_http` is set (development; warned at startup). Otherwise it answers 403 before reading credentials |
| C14 | Every tree write checks WebDAV locks held by another subject (423 `locked`). Content and property writes (new version, version restore, `dav.props`, description) check the node: its own lock or an ancestor's depth-infinity lock. A write that adds a member to a folder (new file or folder, copy, move destination, restore from trash) checks the folder the same way. Rename, move, trash and permanent delete also check the folder the node leaves and every lock inside its subtree (RFC 4918 sections 7, 9.6, 9.9). The owner passes on REST and MCP; WebDAV clients must present the token. A worker singleton deletes expired locks |
| C15 | New `ErrorCode::Locked` (423). New hidden, audited events `access_key.created`, `access_key.revoked`, `bucket_alias.created`, `bucket_alias.deleted`. S3 and WebDAV denials write `authz.denied` |
| C16 | REST: `POST`, `GET /v1/access-keys`, `DELETE /v1/access-keys/{id}` (owner or tenant admin, others 404; a scope root the caller cannot read is 404, one that is not a live folder 400); `GET`, `POST /v1/admin/bucket-aliases`, `DELETE /v1/admin/bucket-aliases/{name}` (`rustdrive:admin`, admin role). Creating a credential needs `rustdrive:write` and a non-guest role |
| C17 | Shared code written in wave 1: `usecases/object_paths` (bucket or `/dav/<slug>` to root, path to node, scope and readability checks) for both protocols, the full `impl S3` delegating to per-area modules that answer `NotImplemented`, and the dav-server wiring with stubbed file and lock systems |
| C18 | Configuration sections `s3`, `dav` and `access_keys`, each in its own `config/<section>.rs` file, so the three parallel phase-4 changes touch `config.rs` with one line each |

## Risks / Trade-offs

| Risk (register, phase 4) | Mitigation in this change |
| --- | --- |
| WebDAV Basic auth | TLS only; app passwords, never the account password; scoped and revocable; `last_used_at` shown in settings; auth-failure rate limits |
| Large files through API nodes (phases 1, 7) | PUT/GET stream with backpressure; S3 Range and multipart map to segment-aligned decrypt and to resumable sessions |
| RustFS maturity (phases 0–1) | No change: S3 and DAV roles reach RustFS only through `BlobStore` |
| Sealed S3 secrets are decryptable server-side | Required by SigV4. Sealed with the tenant KEK; shredding the KEK invalidates all keys; secrets never logged |
| s3-tests includes behavior we chose not to support | We curate a subset and check the list in; every excluded test needs a reason in `tests/s3/EXCLUDED.md` |
| Finder/Explorer quirks (temp files, `._` files) | Manual checklist per release; ignore-list for AppleDouble files configurable per tenant |
