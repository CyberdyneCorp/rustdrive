# Design: Phase 4a — S3-compatible API and WebDAV

## Context

By the start of phase 4, phases 1–3 provide the application core: tree, uploads (tus + simple), streamed and decrypted downloads, versions, trash, ReBAC checks, metadata namespaces, events and the audit log. S3 and WebDAV are two more **interfaces** (D1) over that core. They must not reach PostgreSQL, RustFS, the KMS or Pyloros on their own. Both run as roles of the single binary (D4): `--role s3` and `--role dav`. Either can run on the same node as `api` or on its own nodes.

## Goals / Non-Goals

**Goals:**
- An S3 and a WebDAV surface that reuse the existing use cases unchanged, so encryption (D8), versions, events (D9) and audit apply automatically.
- Credentials that aren't OAuth tokens, but still resolve to a Pyloros identity, with every request going through ReBAC.
- Client compatibility proven in CI (s3-tests subset, rclone/aws-cli/mc, litmus).

**Non-Goals:**
- Presigned URLs for private objects, bucket policies/ACLs, object lock, lifecycle, replication.
- WebDAV Class 3, CalDAV/CardDAV.
- Hooks on these paths. They come for free in phase 5 through the shared upload use case.

## Decisions

### D-4a.1 Credentials are a Rustdrive concept behind `CredentialStore` (D1, D5)
- New port `CredentialStore` in `application` (create, list, revoke, find by key ID, touch last-used); adapter in `adapters/postgres` on the `access_keys` table.
- S3 secrets must stay recoverable, because SigV4 verification needs the secret to recompute the HMAC. They are sealed with the tenant KEK through `Kms` (D8) and kept as ciphertext in `access_keys.secret`. WebDAV app passwords are only compared, so they are stored as Argon2id hashes.
- An authenticated credential produces the same `Principal` that a JWT produces in phase 1 (user ID, tenant, roles from a cached Pyloros role lookup), plus a `CredentialScope { read_only, root_node_id }`. Use cases take the `Principal`, so ReBAC through `AuthzPort` runs unchanged. The scope is checked first, as a cheap pre-filter, and can only narrow access.
- `last_used_at` is written at most once per minute per credential, to avoid a write per request.
- Revocation: a `access_key.revoked` event is written (D9). Each node keeps a short-TTL credential cache, and the `LISTEN/NOTIFY` wake-up from phase 1 evicts the entry, so revocation takes effect on the next request everywhere.

### D-4a.2 S3 facade on s3s (D2)
- `crates/interfaces/s3` implements the s3s `S3` trait. Each operation is a thin translation to an application use case: `ListObjectsV2` → `ListChildren` / `ListByPrefix`, `PutObject` → `UploadFile`, `CopyObject` → `CopyNode`, `DeleteObject` → `TrashNode`.
- s3s does the protocol parsing and SigV4 verification. It calls our `S3Auth` implementation, which looks up the secret through `CredentialStore`.
- Bucket resolution: drive slug → drive. Bucket aliases live in a small `bucket_aliases(tenant_id, name, node_id)` table, managed by admins via REST. Key → node goes through an ltree path lookup (the phase-1 index).
- Listing pages a folder's children from Postgres, then filters them with `check/bulk` per page (phase-2 pattern), so the p99 listing budget still holds. A flat `prefix` without a delimiter walks the subtree by ltree path, in key order.
- Multipart: S3 multipart state maps onto the existing resumable-upload session (phase 1) — each part is encrypted into a RustFS multipart part under a staging key. `CompleteMultipartUpload` runs the normal commit transaction. Because part sizes vary, each S3 part is re-chunked into the 1 MiB AEAD segments. The session row stores the running offset, so any node can accept the next part. A worker job aborts sessions older than the configured expiry (default 7 days).
- ETag = a hash of the version ID and blob locator. It is stable per version and reveals no plaintext hash.
- Unsupported operations return `NotImplemented` by default from the s3s trait.

### D-4a.3 WebDAV facade on dav-server (D1)
- `crates/interfaces/webdav` implements dav-server's `DavFileSystem` over the application core. The write path buffers nothing: PUT streams into `UploadFile` with backpressure.
- Locks: implement `DavLockSystem` over a `dav_locks(token, node_id, owner_id, scope, depth, expires_at)` table. Expiry is enforced at read time, and the GC singleton (phase 7) deletes expired rows. Lock checks are part of the write use-case precondition, so a REST write also sees the DAV lock (`423`).
- Dead properties: PROPPATCH writes the `dav.props` namespace through the phase-3 metadata use case, keyed by `{ns}local`.
- `Depth: infinity` is refused, to bound PROPFIND cost.
- Basic auth over TLS. Development mode allows HTTP only when `RUSTDRIVE_DEV_INSECURE_DAV=1`, and the node logs a warning at startup.

### D-4a.4 Rate limiting
A shared token bucket per (credential key ID) and per (client IP) for failed authentications. It uses the in-memory `moka` cache per node in v1; per-node limits are acceptable at this phase, and phase 7 can move to Redis if needed. A limited request gets `429` / `SlowDown`.

### D-4a.5 Web settings screen (D11)
`AccessKeysVM.svelte.ts` holds the list, the create form state and the one-time secret, and is injected with the generated `AccessKeysService`. The view only binds. The secret lives only in the view-model state, which is cleared when the dialog closes.

## Risks / Trade-offs

| Risk (register, phase 4) | Mitigation in this change |
| --- | --- |
| WebDAV Basic auth | TLS only; app passwords, never the account password; scoped and revocable; `last_used_at` shown in settings; auth-failure rate limits |
| Large files through API nodes (phases 1, 7) | PUT/GET stream with backpressure; S3 Range and multipart map to segment-aligned decrypt and to resumable sessions |
| RustFS maturity (phases 0–1) | No change: S3 and DAV roles reach RustFS only through `BlobStore` |
| Sealed S3 secrets are decryptable server-side | Required by SigV4. Sealed with the tenant KEK; shredding the KEK invalidates all keys; secrets never logged |
| s3-tests includes behavior we chose not to support | We curate a subset and check the list in; every excluded test needs a reason in `tests/s3/EXCLUDED.md` |
| Finder/Explorer quirks (temp files, `._` files) | Manual checklist per release; ignore-list for AppleDouble files configurable per tenant |
