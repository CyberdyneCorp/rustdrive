# Proposal

Phase 6 · Decentralized storage & publishing ([ROADMAP.md](../../../ROADMAP.md)). About 3 weeks.

## Why

Tenants want durable copies outside their own cluster (IPFS pins, permanent Arweave storage), external proof that their audit log was not rewritten, and a way to publish a folder as a public website. Rustdrive encrypts every blob by default (D8), so these features need a careful boundary: ciphertext may go anywhere, but plaintext leaves only through an explicit, confirmed publish.

## What Changes

- Pin a file's encrypted blob to IPFS (`POST/DELETE /v1/files/{id}/ipfs/pin`) through a Kubo sidecar or IPFS Cluster. The CID is verified and recorded. A remote Pinning Service API is optional.
- Archive a file's encrypted blob to Arweave (`POST /v1/files/{id}/arweave`) as a signed ANS-104 data item with Rustdrive tags. A cost estimate and a confirmation come first, and the upload is charged to tenant credits. An anchor-only mode writes just the hash and metadata.
- Report per-file storage state (`GET /v1/files/{id}/storage`): RustFS, IPFS pin state and CID, Arweave state and transaction ID.
- Anchor signed audit checkpoints to Arweave (hash only), and extend `audit verify` to check anchors.
- Publish a folder as a website (`POST/GET/DELETE /v1/folders/{id}/site`) to three targets: the Rustdrive `sites` role on a separate registrable domain, IPFS with IPNS and DNSLink, or Arweave with a path manifest and optional ArNS name. Each publish is an immutable snapshot and needs `site.publish` plus an explicit confirmation.
- Emit `ipfs.pinned`, `arweave.confirmed` and `site.published` events; audit every pin, archive, publish and unpublish.
- Web app: storage status per file, pin and archive actions with a cost confirmation, site publishing with the confirmation dialog, and a published-sites list.

## Non-goals

- Key capsules for sharing an encrypted IPFS/Arweave copy outside Rustdrive (backlog).
- Storage tiers and lifecycle rules that move data by folder policy (backlog).
- Filecoin deals.
- Server-side rendering or dynamic sites; sites are static snapshots.
- Buying Arweave credits inside Rustdrive; credits come from Pyloros entitlements.

## Capabilities

### New Capabilities

- `ipfs-storage`: pinning encrypted blobs to IPFS, CID verification, unpinning, pin state reporting.
- `arweave-storage`: archiving encrypted blobs or hash-only anchors to Arweave, cost estimate, credits, confirmation tracking.
- `audit-anchoring`: anchoring signed audit checkpoints to Arweave and verifying anchors.
- `site-publishing`: publishing folder snapshots as static websites on Rustdrive, IPFS or Arweave, with the plaintext-release safeguards.
- `web-publishing`: web screens for storage status, pin and archive actions, and site publishing.

### Modified Capabilities

None. Phase 1–5 capabilities are not archived yet; this change only adds capabilities.

## Impact

- New adapters: `adapters/ipfs-kubo` (`IpfsPort`), `adapters/arweave` (`ArweavePort`); new interface: `interfaces/sites` (the `sites` role).
- Worker job kinds: `ipfs.pin`, `ipfs.unpin`, `arweave.upload`, `arweave.poll`, `audit.anchor`, `site.build`.
- Tables (migrations 0900–0904): per-file-version `ipfs_pins` and `arweave_archives` (a blob is shared by every file with the same content, so nothing is stored on `blobs`), `ipfs_remote_pinning`, `ipfs_worker_heartbeats`, `tenant_credits` and `credit_ledger`, `confirmation_tokens`, `audit_anchoring` and `audit_anchors`, `sites`, `site_snapshots` and `site_snapshot_files` (streams.md C1, C2).
- RBAC permissions used: `drive.storage.pin_ipfs`, `drive.storage.arweave_upload`, `drive.site.publish`, held by the admin role and granted to members through organization permissions (streams.md C3).
- Deploy: Kubo sidecar or IPFS Cluster and arlocal added to the compose stack; a sites domain and wildcard TLS for production.
- Secrets: one installation Arweave wallet (`arweave.wallet_file`), read only by the worker role (streams.md C11).
- Docs: the privacy policy section on crypto-shredding for permanent copies.
