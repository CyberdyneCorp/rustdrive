# Design

## Context

Blobs are stored as segmented-AEAD ciphertext with per-tenant convergent or random DEKs (phase 1, D8). The audit log already writes signed checkpoints (phase 1). Workers claim jobs from the Postgres queue (D6) and are the only role that talks to IPFS and Arweave. This change adds `IpfsPort`, `ArweavePort` and the `sites` role. Reference: [docs/architecture.md](../../../docs/architecture.md), "Decentralized storage & publishing" and "Tamper-evident audit log".

## Goals / Non-Goals

**Goals:**
- Ciphertext-only copies on IPFS and Arweave by default, with verified CIDs and tracked confirmations.
- External, content-free proof of audit-log ordering.
- Static site publishing whose plaintext release is always deliberate, permission-checked, confirmed and audited.

**Non-Goals:**
- Key capsules, Filecoin, tiering policies, dynamic sites.
- A native Rust IPFS node (D7 keeps Kubo).

## Decisions

### IPFS through Kubo RPC or IPFS Cluster behind `IpfsPort` (D1, D7)
`IpfsPort` has `add_stream`, `pin`, `unpin`, `pin_status`, `ipns_publish` and `remote_pin`. The `ipfs-kubo` adapter calls the Kubo RPC (`/api/v0/add?cid-version=1&raw-leaves=true`) or the Cluster REST API. The `ipfs.pin` job streams ciphertext from `BlobStore` into `add` while computing the CID locally (same chunker and raw-leaves layout), compares the two, then pins. Multi-node installs require Cluster; the worker readiness check enforces it. The remote Pinning Service API is a second adapter call made after the local pin.

### Arweave through `ArweavePort` with a bundler adapter (D1)
`ArweavePort` has `estimate`, `upload_data_item`, `status`. The adapter builds and signs ANS-104 data items with the tenant's wallet key, which `Kms`/the secret store unwraps only on the worker. It uploads via Turbo or a configured bundler URL. **Spike (first week):** evaluate Rust ANS-104 crates for signing and serialization. If none is solid, implement the data-item format directly and test it against the reference vectors from the ANS-104 spec and arbundles. CI uses arlocal instead of mainnet.

### Two-step confirmation tokens for permanent or public actions (D8)
Arweave archives and site publishes use the same pattern. The first call returns a preview and a single-use, 10-minute token bound to (actor, target object, parameters hash). The second call must present it. Tokens are stored hashed. This makes "explicit confirmation" a server-side guarantee, not just a UI dialog, and covers MCP and CLI callers too.

### Credits from Pyloros entitlements
`CreditsPort` reads the tenant balance (Pyloros entitlement) and records debits and refunds in a local ledger table. Debits are reserved when the upload job starts and refunded if confirmation fails.

### Audit anchoring as job kind `audit.anchor`
The phase-1 checkpoint writer (advisory-lock singleton) enqueues `audit.anchor` after signing a checkpoint when anchoring is enabled. The data item holds `{tenant, seq, head_hash, signature, at}` with tags `App-Name: Rustdrive`, `Type: audit-checkpoint`. `audit verify` gains an anchor step behind a `--anchors` flag (on by default when anchoring is enabled). An unreachable gateway reports `unchecked` and exits with status 3, distinct from tamper failure (status 1).

### Site snapshots and the `sites` role (D4, D8)
A publish creates a `site_snapshots` row listing (path → version ID) for every file under the folder at confirmation time. The snapshot never follows later edits.
- **rustdrive target:** the `sites` role resolves the `Host` to a slug, looks up the current snapshot, decrypts and streams the version (`Cache-Control` with the snapshot ID as ETag). It serves from a separate registrable domain, with no cookies, a strict CSP (`default-src 'self'`; configurable per site), `X-Content-Type-Options: nosniff`, and no listings by default. Static assets may use RustFS presigned URLs only for this published plaintext, per D8.
- **ipfs target:** the `site.build` job decrypts each file into a UnixFS DAG via `add` with wrap-directory, pins the root and publishes it under a per-site IPNS key stored in the secret store.
- **arweave target:** `site.build` uploads each file and a path manifest (`arweave/paths`, index + fallback), then optionally registers ArNS.

### Web (D11)
New view models: `StorageStatusVM`, `ArchiveDialogVM`, `PublishDialogVM`, `SitesListVM`. All take `ApiClient` and `ChangeFeed` through injected interfaces and are unit-tested with fakes. Dialogs render the server preview; they never compute costs or counts themselves.

## Risks / Trade-offs

| Risk (register) | Mitigation in this change |
| --- | --- |
| Accidental public or permanent publication | IPFS pins and Arweave archives carry ciphertext only; plaintext only via site publish with `site.publish` + manage access + a server-side confirmation token; typed-slug confirmation for Arweave in the web app; anchor-only Arweave mode; every publish audited |
| GDPR erasure vs. Arweave/IPFS permanence | Crypto-shredding: destroying the DEK or tenant KEK makes permanent ciphertext copies unreadable; storage state reports `shredded`; documented in the privacy policy. Published plaintext Arweave sites cannot be erased, which the preview states before confirmation |
| Rust ANS-104 tooling is thin | Week-one spike; fall back to a direct implementation tested against reference vectors; arlocal in CI |
| Convergent ciphertext on public IPFS links identical files within a tenant | Same as today inside RustFS: dedup is per tenant and object names are HMAC'd; confidential folders use random DEKs, so their pins share nothing |
| Sites domain not chosen yet | Follow-up action from ROADMAP.md: choose and register the sites domain before this phase starts; the `sites` role refuses to start if `sites_domain` shares a registrable domain with `app_domain` (checked against the public suffix list) |
| Bundler or gateway outages | Jobs retry with backoff; unconfirmed uploads fail after a window and refund credits; verify reports `unchecked` instead of passing |
