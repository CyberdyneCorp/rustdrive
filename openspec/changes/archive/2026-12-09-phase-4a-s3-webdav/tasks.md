# Tasks

## 1. Access keys and app passwords

- [x] 1.1 Add migration for `access_keys` and `bucket_aliases`; verify `sqlx migrate run` succeeds on the compose stack and `cargo sqlx prepare --check` passes
- [x] 1.2 Add the `CredentialStore` port and `CredentialScope` type in `application`; verify unit tests with an in-memory fake cover create, list, revoke, expiry
- [x] 1.3 Implement the Postgres adapter, sealing S3 secrets with the tenant KEK and hashing app passwords with Argon2id; verify integration tests show the secret column never holds plaintext
- [x] 1.4 Add `POST/GET/DELETE /v1/access-keys` with utoipa docs; verify API tests cover create (secret shown once), list without secrets, guest `403`, scope root not readable `404` (decision C16), cross-user revoke `404`
- [x] 1.5 Map a credential to a `Principal` + scope, with per-node cache eviction on `access_key.revoked`; verify a two-node test where a key revoked on node A fails on node B on the next request
- [x] 1.6 Add throttled `last_used_at` updates and auth-failure rate limits; verify tests for the one-minute throttle and the `429` after N failures
- [x] 1.7 Document credentials in `docs/access-keys.md`; verify the documented curl examples run against compose

## 2. S3 API

- [x] 2.1 Create `crates/interfaces/s3` with an s3s service, SigV4 auth through `CredentialStore`, and wire `--role s3`; verify `rustdrive serve --role s3` answers ListBuckets for a valid key and `403` for anonymous and bad-signature requests
- [x] 2.2 Implement bucket/alias resolution and ListObjectsV2 (prefix, delimiter, pagination) with `check/bulk` filtering; verify tests for common prefixes, hidden unreadable children, trashed nodes hidden, continuation tokens
- [x] 2.3 Implement GetObject/HeadObject with Range and conditional headers; verify ranged reads across segment boundaries return the exact plaintext bytes and a read without permission is `403` and audited
- [x] 2.4 Implement PutObject, CopyObject, DeleteObject(s) through the shared use cases; verify versions, events and audit rows are identical to a REST upload of the same bytes, and that copy reuses the blob
- [x] 2.5 Implement multipart upload on the resumable-session machinery, with an expiry job; verify a test uploading parts through two nodes and an abort test that leaves no node, version or staged object
- [x] 2.6 Map tagging to `s3.tags` and `x-amz-meta-*` to `s3.meta`; verify round-trip through the REST metadata endpoint
- [x] 2.7 Return `NotImplemented` for unsupported operations; verify PutBucketPolicy and PutObjectLockConfiguration return `501`
- [x] 2.8 Enforce credential scope (read-only, root folder) on every operation; verify a denial matrix test (operation × scope) passes
- [x] 2.9 Add the curated ceph/s3-tests subset plus rclone, aws-cli and mc smoke scripts to CI, with `tests/s3/EXCLUDED.md`; verify the CI job is green
- Moved to `verification-backlog` 2.1: 2.10 Document the S3 endpoint, bucket mapping and supported operations in `docs/s3.md`; verify the documented rclone config mounts the compose stack

## 3. WebDAV

- [x] 3.1 Create `crates/interfaces/webdav` with a `DavFileSystem` over the application core, app-password Basic auth, TLS-only enforcement and `--role dav`; verify PROPFIND on `/dav/` lists readable drives and a wrong password gets `401`
- [x] 3.2 Implement GET/HEAD with Range, PUT through `UploadFile`, DELETE to trash, MKCOL, COPY and MOVE; verify PUT-over-existing creates a new version, MOVE keeps the node ID, and read-only writes are `403`
- [x] 3.3 Refuse `Depth: infinity` and map dead properties to `dav.props`; verify PROPPATCH/PROPFIND round-trip and the `propfind-finite-depth` response
- [x] 3.4 Add the `dav_locks` migration and a Postgres-backed lock system, and make the write use cases honor locks; verify a two-node test where a lock taken on node 1 yields `423` on node 2, plus expiry and foreign-unlock `403` tests
- [x] 3.5 Add litmus (basic, copymove, props, locks) to CI; verify the job is green
- Moved to `verification-backlog` 2.2: 3.6 Write the manual client checklist (Finder, Explorer, davfs2, rclone) in `docs/webdav.md`, with mount instructions; verify it by running the checklist once against compose and recording the result in the PR

## 4. Web settings: access keys

- [x] 4.1 Regenerate the API client and add `AccessKeysService`; verify `svelte-check` passes
- [x] 4.2 Add `AccessKeysVM.svelte.ts` (list, create, one-time secret, revoke); verify Vitest tests with a fake service cover guest mode, secret cleared on close, revoke flow
- [x] 4.3 Add the Settings → Access keys view and route, with a folder picker limited to readable folders; verify Testing Library tests for create and revoke interactions
- [x] 4.4 Add a Playwright flow: create an S3 key, use it with aws-cli to list a bucket, revoke it, see the next aws-cli call fail, and confirm the secret is in no browser storage; verify it passes against compose

## 5. Exit gate

- [x] 5.1 Re-check the phase-4a exit gate from ROADMAP.md: the ceph/s3-tests subset and litmus pass in CI on the compose stack
- [x] 5.2 Run `openspec validate --all --strict`, `cargo clippy -D warnings`, `cargo test` and the web test suite; verify all are green
