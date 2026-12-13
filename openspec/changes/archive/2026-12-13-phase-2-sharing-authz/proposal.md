# Proposal: Phase 2 — Sharing & authorization

Roadmap phase: **2 · Sharing & authz** (3 weeks). See [ROADMAP.md](../../../ROADMAP.md).

## Why

After phase 1, every file is visible only to its owner and drive organizers. Rustdrive cannot be a shared drive until per-file sharing exists. Every later interface (S3, WebDAV, MCP, CLI, TUI, webhooks) also relies on one authorization path. Phase 2 delivers that path on Pyloros ReBAC (D5) before more interfaces multiply the surfaces to secure.

## What Changes

- Installs the Rustdrive ReBAC model (group, drive, folder, file) in Pyloros through the scripted setup. Rustdrive becomes the only writer of those relationships.
- Every read, write, comment and manage decision for a file, folder or drive goes through one authorization check, inherited along the `parent` relation.
- Listings filter each page with one bulk check. Downloads, version reads and change-feed reads are filtered the same way.
- Users can share files and folders with users, groups and organizations as viewer, commenter, editor or owner, and can transfer ownership.
- Adds a "shared with me" view, backed by a local projection kept consistent through the outbox.
- Share links: view, comment or edit role, with optional expiry, password and download cap. They are resolved locally from a hashed token.
- Upload-only file requests: anonymous or signed-in uploaders, per-uploader subfolders, rate limits, size and count caps, and a virus scan before the owner sees a file.
- Product-level RBAC permissions (`drive.create_shared`, `drive.admin.audit`, …) are enforced from token claims.
- Web: share dialog, share-link management, file-request management, and the public share-link and file-request upload pages.

## Non-goals

- Metadata, annotations, comments and search (phase 3). Comment-role sharing is granted here; the comment feature arrives in phase 3.
- S3 access keys and WebDAV app passwords (phase 4a).
- Webhooks and SSE delivery of `permission.*`, `link.*` and `file_request.*` events (phase 5). This phase only records those events in the change feed.
- Pre-commit WASM hooks on file-request uploads (phase 5). Until then, only the virus scan gates visibility.
- A CyberdyneAuth adapter, and quotas or billing for shares.

## Capabilities

### New Capabilities

- `access-control`: ReBAC model, permission checks with inheritance, filtered listings and reads, RBAC product permissions, decision caching and audit of denials.
- `sharing`: grants to users, groups and organizations, role changes, revocation, ownership transfer, and shared-with-me.
- `share-links`: token links with role, expiry, password and download cap, scoped to one subtree.
- `file-requests`: upload-only request links, per-uploader subfolders, abuse controls and owner notification events.
- `web-sharing`: SvelteKit screens for sharing, links and file requests, plus the public link and upload pages.

### Modified Capabilities

None. Phase 1 capabilities are not archived yet; their interaction with authorization is specified inside `access-control`.

## Impact

- Code: new `AuthzPort` implementation in `adapters/auth-pyloros` (ReBAC client, decision cache); new use cases in `application` for sharing, links and file requests; Postgres tables `share_links`, `file_requests`, `share_index`; outbox relay for relationship writes.
- APIs: `/v1/files/{id}/permissions`, `/transfer-ownership`, `/links`, `/v1/s/{token}`, `/v1/folders/{id}/requests`, `/v1/r/{token}/uploads`, `/v1/shared-with-me`.
- Dependencies: pinned Pyloros image in CI; ClamAV in the compose stack; `cyberauth` setup script extended with the ReBAC model.
- Web: new view models and views under `web/src/lib`, plus public routes `/s/[token]` and `/r/[token]`.
