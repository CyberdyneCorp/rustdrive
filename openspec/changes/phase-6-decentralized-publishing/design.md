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

### Decisions taken before wave 1 (C1–C27)

Phases 1–5 shipped code the decisions above did not assume: no IPFS or Arweave columns on `blobs` (and blobs shared across files by convergent dedup), append-only audit checkpoints written by a role that cannot enqueue jobs, `drive.*` permission names, an egress guard that is HTTPS-only with a 1 MiB buffered response, no secret store, no entitlement adapter, no app-domain setting, Kubo already in the compose stack, and `NotWired` accessor defaults. The decisions in [streams.md](streams.md) section 0 settle the differences; every stream treats them as fixed, and where they refine a decision above, they win. In short:

| # | Decision |
| --- | --- |
| C1 | Migrations 0900–0999; 0900–0919 create every phase-6 table; streams use reserved sub-ranges |
| C2 | Pins and archives are per-file-version rows in their own tables; the Kubo pin is per CID and released when no row references it; an orphan sweep replaces edits to purge paths; `shredded` is derived from the blob state |
| C3–C4 | Permissions `drive.storage.pin_ipfs`, `drive.storage.arweave_upload`, `drive.site.publish` (admins by default); feed-visible, audited `ipfs.*`, `arweave.*`, `site.*` events; checkpoint anchors write no event |
| C5–C7 | `IpfsPort` and `RemotePinningPort`; a local streaming UnixFS builder checks every CID; IPFS modes `off`/`sidecar`/`cluster` with heartbeat-based readiness |
| C8 | Confirmation tokens in `confirmation_tokens`, 409 `confirmation_invalid`, one shared use case |
| C9 | Kubo and Cluster are operator infrastructure outside the egress guard; remote pinning, the Arweave gateway and bundler, and anchor verification go through it, with a new streaming send |
| C10–C12 | ANS-104 data items signed by one installation wallet; `direct` (arlocal) and `bundler` transports; anchor-only items hold the plaintext SHA-256; a local credits ledger in winston with operator grants and 402 `insufficient_credits` |
| C13–C14 | `audit_anchors` plus an `audit.anchor_scan` singleton anchor the newest checkpoint once per interval; verification finds anchors on the gateway by tags and owner; CLI exit 3 for `unchecked`; docs in `docs/audit.md` |
| C15–C17 | Snapshots of live files only, with limits; the `sites` role decrypts and streams, caches lookups for 30 s and checks registrable domains against the configured app hosts; custom domains for the IPFS target only |
| C18–C20 | Sealed per-site IPNS keys with a republish singleton; unpublish points the name at an empty directory; ArNS is record-only; confirmation threshold and window are configuration |
| C21–C27 | Cluster and arlocal in compose and `decentral.yml`, pinned by version and checksum, downloads in `.compat/`; `NotWired` defaults until task 7.6; web panels and dialogs render the server preview; no MCP or CLI publishing commands; configuration in `config/{ipfs,arweave,sites,publishing}.rs`; a CI check keeps the decrypting reader out of the pin and archive paths |

## Risks / Trade-offs

| Risk (register) | Mitigation in this change |
| --- | --- |
| Accidental public or permanent publication | IPFS pins and Arweave archives carry ciphertext only; plaintext only via site publish with `site.publish` + manage access + a server-side confirmation token; typed-slug confirmation for Arweave in the web app; anchor-only Arweave mode; every publish audited |
| GDPR erasure vs. Arweave/IPFS permanence | Crypto-shredding: destroying the DEK or tenant KEK makes permanent ciphertext copies unreadable; storage state reports `shredded`; documented in the privacy policy. Published plaintext Arweave sites cannot be erased, which the preview states before confirmation |
| Rust ANS-104 tooling is thin | Week-one spike; fall back to a direct implementation tested against reference vectors; arlocal in CI |
| Convergent ciphertext on public IPFS links identical files within a tenant | Same as today inside RustFS: dedup is per tenant and object names are HMAC'd; confidential folders use random DEKs, so their pins share nothing |
| Sites domain not chosen yet | `sites.domain` is configuration (placeholder `rustdrive-sites.example`, `sites.localhost` in development and CI), so the phase does not wait for it; registering the domain stays a ROADMAP follow-up that blocks production. The `sites` role refuses to start if `sites.domain` shares a registrable domain with any configured app host (public suffix list; streams.md C16) |
| Bundler or gateway outages | Jobs retry with backoff; unconfirmed uploads fail after a window and refund credits; verify reports `unchecked` instead of passing |
