# Proposal: Phase 4a — S3-compatible API and WebDAV

Roadmap: phase 4 of [ROADMAP.md](../../../ROADMAP.md). Phase 4 runs as three parallel changes: 4a (this one, S3 + WebDAV), 4b (MCP + CLI) and 4c (TUI). 4a depends on phases 1–3 being in place; it does not depend on 4b or 4c.

## Why

Most existing tools speak S3 or WebDAV, not Rustdrive's REST API: rclone, aws-cli, mc, backup software, macOS Finder, Windows Explorer and davfs2. Exposing the drive through both protocols makes Rustdrive usable from those tools on day one. Both protocols need credentials that aren't OAuth tokens, so this change also adds scoped access keys and app passwords.

## What Changes

- Add per-user **access keys** (S3 SigV4 key pairs) and **app passwords** (WebDAV), issued by Rustdrive and mapped to the user's Pyloros identity. They can be scoped to read-only and/or one folder subtree, can expire, are revocable and record when they were last used.
- Add an **S3-compatible API** (the `s3` role): bucket = drive, plus optional bucket aliases for folders; key = path. Supports ListObjectsV2 with prefix/delimiter, Get, Put, Head, Delete, Copy and multipart upload. Tagging maps to the `s3.tags` metadata namespace and user metadata to `s3.meta`.
- Add a **WebDAV** endpoint at `/dav` (the `dav` role): Class 1 + 2, with locks stored in PostgreSQL so they hold across nodes. Each PUT is a new version, and dead properties map to the `dav.props` metadata namespace.
- Add a **web settings screen** for creating, listing and revoking access keys and app passwords.
- Every request through either protocol goes through the same application core: ReBAC checks, encryption, versions, events, audit.

## Non-goals

- Presigned RustFS URLs for private content. Encryption rules them out (D8): stored bytes are ciphertext, so storage-level presigned URLs exist only for published site assets in phase 6. A presigned URL signed with a Rustdrive access key is different: it is query-string SigV4 authentication through the S3 gateway, which decrypts like any other request (see the `s3-api` spec).
- S3 bucket policies, ACL APIs, object lock/WORM, versioning APIs, lifecycle rules and replication. Sharing stays in ReBAC (phase 2).
- WebDAV Class 3, CalDAV/CardDAV, and the DAV quota properties beyond what clients need to mount.
- Pre-commit upload hooks on S3/WebDAV writes. They arrive with phase 5 and apply automatically, because both protocols use the shared upload use case.
- MCP, the CLI (4b) and the TUI (4c).

## Capabilities

### New Capabilities

- `access-keys`: issuing, scoping, listing, revoking and authenticating S3 access keys and WebDAV app passwords.
- `s3-api`: S3-compatible protocol surface mapped onto drives, folders, files and versions.
- `webdav-api`: WebDAV Class 1 + 2 surface at `/dav`, with cross-node locks and version-per-PUT.
- `web-access-keys`: web settings screen to manage access keys and app passwords.

### Modified Capabilities

None. Earlier-phase capabilities are not archived yet; this change only adds new ones.

## Impact

- New crates: `crates/interfaces/s3`, `crates/interfaces/webdav`. New use cases and repo for access keys in `application` and `adapters/postgres`.
- New REST endpoints: `POST/GET/DELETE /v1/access-keys`.
- New tables: `access_keys`, `dav_locks`. Migrations are added.
- `rustdrive serve` gains working `s3` and `dav` roles.
- Web: new Settings → Access keys screen (view model, view, Playwright flow).
- CI: ceph/s3-tests subset, rclone/aws-cli/mc smoke tests, and litmus against the compose stack.
