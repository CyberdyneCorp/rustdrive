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

### Contract refinements made in wave 1 (W1-CORE)

Choices W1-CORE made while writing the contracts, within the decisions above. Wave-2 streams treat them as fixed.

| Topic | Refinement |
| --- | --- |
| Migrations (C1) | Five files: `0900_ipfs`, `0901_arweave_credits`, `0902_confirmation_tokens`, `0903_audit_anchoring`, `0904_sites`. The schema enforces one live pin per file version, one live site per slug across tenants and per folder, one reservation per credit reference that ends (settles or refunds) at most once, a balance never below zero, IPFS-only custom domains and normalised snapshot paths (`COLLATE "C"`, so a directory's files are one index range). `sites.current_snapshot_id` references its snapshot with a deferred foreign key |
| `Tx` accessors (C22) | `confirmation_tokens` is a required accessor: W1-CORE writes both the fake and the Postgres repository, so it never had a `NotWired` default. The eight others default to `NotWired` (`application/src/not_wired.rs`) until task 7.6 |
| Publishing ports (C22) | `application::publishing::Publishing { ipfs, remote_pinning, arweave, confirmations }`; a `None` port is a mode set to `off` and its accessor answers 503 `unavailable`. The api role installs it as a request extension (`rustdrive_http::publishing::layer`), as phase 5 did for the egress client, so `AppState` and every existing router are unchanged; handlers take the `PublishingPorts` extractor. `FakeWorld::publishing()` gives tests every port on its fakes |
| Plaintext carriers (C27) | `CiphertextStream`/`CiphertextSource` (opened only from `BlobStore::get`) feed pins and full archives; `PlaintextSource`, `ItemData::Plaintext` and `DirectoryEntry` carry published files. `check_plaintext_boundary.py` also allows `usecases/sites/serve.rs`, which streams a published snapshot for the `sites` role (the W2-SITES-ROLE risk: call `content::read::read_range`), besides `sites/build.rs` and `arweave/anchor_file.rs` |
| Confirmation tokens (C8) | `Confirmations::issue` stores the token in its own transaction; `Confirmations::redeem(tx, ctx, now, token, request)` marks it used in the caller's. The parameters hash is SHA-256 of the RFC 8785 JSON of the request, so key order does not matter. `ConfirmationPurge` (`confirmations.purge`, hourly) is complete |
| Job placeholders | `jobs::PendingJob` (every job retried) and `jobs::PendingSingleton` (ticks do nothing) register each phase-6 kind and singleton under the `KIND`/`NAME` constants in its stream's use-case file; a stream swaps its own wiring file to the real handler |
| REST contract | 13 operations. The estimate (`archiveFile`) and the preview (`publishSite`) answer 200; the confirmed archive 202, the confirmed publish 201. Amounts of winston are decimal strings. Requests that take a confirmation token refuse unknown fields, so a client cannot smuggle a cost or a count. `insufficient_credits` carries `balance` and `required`. The verify report's `anchors` is absent until W2-ANCHOR runs the step |
| Configuration (C26) | `arweave.gateway_url` is required by api and worker nodes with `arweave.mode` not `off`, `arweave.wallet_address` by api nodes, `arweave.wallet_file` by workers, `arweave.bundler_url` by workers in `bundler` mode; `ipfs.rpc_url` by workers in `sidecar` or `cluster` mode, `ipfs.cluster_url` in `cluster` mode. `sites.cache_seconds` is at most 60 (unpublish within 60 s), `sites.domain` a lower-case DNS name |
| Compose and CI (C21) | arlocal runs as the published `textury/arlocal:v1.1.66` image pinned by digest rather than a local `deploy/arlocal` build: `check_image_pins.py` refuses services without an image. CI still installs arlocal with `npm ci` from `tests/arweave/package-lock.json` and checks its integrity (`tests/arweave/check-lock.cjs`). One transitive dependency departs from "every package by its lockfile integrity": `avsc` is locked as a git dependency (`Irys-xyz/avsc` at commit `a730cc8018b79e114b6a3381bbb57760a24c6cef`), for which npm records no integrity; `check-lock.cjs` fails on any package without an integrity other than that one at that commit IPFS Cluster is `ipfs/ipfs-cluster:v1.1.6` (by digest). The Kubo CLI comes from the `v0.43.2` GitHub release, checked by SHA-256 `94b3199660350530438be8bebf51e1e995d0bfae57184294c2f35b9a128378ca` (its published SHA-512 matches) |
| UnixFS builder (C6) | `UnixFsBuilder::finish` returns `Result<Cid, AppError>` and answers 501 until W2-IPFS-PIN implements it, so no caller can record an unchecked CID. `FakeIpfs` answers the raw-leaf CID of the SHA-256 of the content (Kubo's CID up to one chunk) and can script a mismatch |
| Web (C23) | `StorageApi`, `SitesApi` and `CreditsApi` with fakes and 501 HTTP stubs; the drive browser takes optional `onOpenStorage` and `onOpenPublish` (the page passes it only to holders of `drive.site.publish`, from `GET /v1/me`; the view offers it on drives the caller manages, since folders carry no access of their own in the web model) and mounts `views/storage/StoragePanel.svelte` and `views/sites/PublishDialog.svelte`, placeholders the web streams replace; the preview page mounts the storage panel; the shell links `/sites` for `drive.site.publish` |

### Spike results (task 1.2, W2-ARWEAVE-NODE)

No Rust ANS-104 crate is maintained against arbundles, so the fallback applies: `crates/adapters/arweave` implements the format directly. The data item (signature type 1, owner, target, anchor, Avro-encoded tags), the bundle layout, the SHA-384 deep hash and the layer-1 merkle tree (256 KiB chunks and proofs) are written over the workspace's `sha2`; RSA-PSS (SHA-256, salt length 32) comes from the pinned `rsa` crate, and the wallet is an Arweave JWK read only by the worker. The reference is the JavaScript stack arlocal already pins (`tests/arweave/package-lock.json`): `testdata/make-vectors.cjs` makes `testdata/vectors.json` with arbundles 0.6.23 and arweave-js 1.15.7 from a throwaway test wallet, and the unit tests rebuild every item byte for byte, check every signature, deep hash, merkle root and proof, and the layer-1 signature data. `arlocal_data_items_verify_with_arbundles` runs arbundles' own verifier (from `.compat/arlocal/node_modules`) on items and a bundle the adapter writes. Neither transport needs ArNS or Turbo SDK code: `direct` posts a format-2 transaction and its chunks to the gateway, `bundler` streams each signed item to `POST {bundler_url}/tx`, both through `EgressClient::send_stream`.

Workers build the wallet-bearing port with `wiring::publishing::arweave_worker` (checks the wallet's address against `arweave.wallet_address`); API nodes get `arweave()`, which holds only the address and answers 503 `unavailable` to a submission (C11).

`fetch_item` reads `GET /raw/{id}` and falls back to `GET /{id}` on 404: ar.io gateways (arweave.net) redirect `/{id}` to a sandbox subdomain, which the egress guard never follows, and arlocal has no `/raw`. `submit_site` returns the files' item IDs in order with the manifest's item last (`manifest_id` repeats it), refuses an index that is not one of the files, and `status` of a submission with no item and no bundle is `NotFound`; `FakeArweave` behaves the same. A GraphQL page lists each item once, but pages are not de-duplicated against each other.

### Contract refinements made in wave 2 (W2-SITES-CORE)

| Topic | Refinement |
| --- | --- |
| Skipped files (C15) | `skipped` counts trashed files, shortcuts, files without a version and files whose name no URL path can carry. Quarantined and infected files are not counted: the tree hides quarantined files from every walk (phase-3 B9) and a scan deletes infected ones, so they never reach a snapshot and a preview cannot see them. Clients must not expect them in `skipped` |
| Misplaced options (C17) | An option the target does not take (`customDomain` on Rustdrive or Arweave, `listings`/`csp` off Rustdrive, `arnsName` off Arweave) is 400 `invalid_request` naming the option, not 422: no 422 code fits a request-shape error, and the shared `ErrorCode` stays unchanged |
| Snapshot MIME types | Uploads store `Content-Type` as sent; a stored type longer than 255 bytes (the `site_snapshot_files.mime_type` bound) is treated like `application/octet-stream` and replaced by the extension's type |
| Arweave estimates (C8, C12) | The preview and the confirmation price the folder outside any transaction (the confirmation walks once to price, then again in its transaction). The cost is bound into the token, so a gateway price change between preview and confirmation is 409 `confirmation_invalid` |
| Site reservations (C12) | An Arweave publish reserves `CreditRef { kind: site, id: <snapshot id> }`. Unpublish and republish never end it: the `site.build` job of that snapshot settles it after its upload, or refunds it when the site was unpublished or a republish superseded the snapshot before the upload (W2-SITES-BUILD) |

### UnixFS builder: a direct implementation (task 1.4, W2-IPFS-PIN)

`application::ipfs::unixfs` implements Kubo's layout itself instead of adopting a crate: the blocks `ipfs add --cid-version=1 --raw-leaves` writes for a file are raw leaves (256 KiB chunks) and dag-pb nodes with a fixed handful of protobuf fields (links with `Hash`, an empty `Name` and `Tsize`, then UnixFS `Data` with `Type = File`, `filesize` and unpacked `blocksizes`), 174 links per node in boxo's balanced layout. That is about 150 lines over `sha2`, adds no dependency and streams in constant memory (one chunk plus at most 174 links per tree level). It reproduces the pinned Kubo CLI (v0.43.2) on 0 B, 1 B, 1 KiB, 256 KiB, 256 KiB + 1, 1 MiB, 174 chunks, 174 chunks + 1, 175 chunks + 1 and 100 MiB fixtures; the CIDs are recorded in the unit tests and `ipfs_kubo_unixfs_matches_the_cli` re-checks them against the CLI in `decentral.yml`. `FakeIpfs::add` uses the builder, so fakes record Kubo's CID at every size.

## Risks / Trade-offs

| Risk (register) | Mitigation in this change |
| --- | --- |
| Accidental public or permanent publication | IPFS pins and Arweave archives carry ciphertext only; plaintext only via site publish with `site.publish` + manage access + a server-side confirmation token; typed-slug confirmation for Arweave in the web app; anchor-only Arweave mode; every publish audited |
| GDPR erasure vs. Arweave/IPFS permanence | Crypto-shredding: destroying the DEK or tenant KEK makes permanent ciphertext copies unreadable; storage state reports `shredded`; documented in the privacy policy. Published plaintext Arweave sites cannot be erased, which the preview states before confirmation |
| Rust ANS-104 tooling is thin | Week-one spike; fall back to a direct implementation tested against reference vectors; arlocal in CI |
| Convergent ciphertext on public IPFS links identical files within a tenant | Same as today inside RustFS: dedup is per tenant and object names are HMAC'd; confidential folders use random DEKs, so their pins share nothing |
| Sites domain not chosen yet | `sites.domain` is configuration (placeholder `rustdrive-sites.example`, `sites.localhost` in development and CI), so the phase does not wait for it; registering the domain stays a ROADMAP follow-up that blocks production. The `sites` role refuses to start if `sites.domain` shares a registrable domain with any configured app host (public suffix list; streams.md C16) |
| Bundler or gateway outages | Jobs retry with backoff; unconfirmed uploads fail after a window and refund credits; verify reports `unchecked` instead of passing |

## Site build refinements (W2-SITES-BUILD)

Choices W2-SITES-BUILD made within the decisions above.

| Topic | Refinement |
| --- | --- |
| Arweave site confirmations (C20) | The `site.build` job tracks its own submission instead of an `arweave.poll` job: after `submit_site` it queues `site.build` again with payload `{"site", "snapshot", "poll": {"manifest", "bundleTx", "submittedAt"}}`, polled every `arweave.poll_interval_seconds` with the archive rules. At `arweave.confirmations` it settles `CreditRef { Site, snapshot }` and the site records `arweave_manifest_id` and becomes `published`; a definite "not mined" (`NotFound` or `Pending`) past `arweave.confirm_window_hours` refunds it and marks the site `failed`. A status query that fails is never that answer: the poll is retried with backoff, so a gateway outage at the end of the window cannot refund what the wallet paid for. An unpublished site still settles or refunds what it submitted. Accepted risk: the wallet pays when `submit_site` returns and the poll job is queued right after in its own transaction; a worker that dies in between, or a failed enqueue, makes the retried build submit and pay again (there is no durable record of an in-flight submission before the poll job) |
| Build outcome events | A finished build writes a second audited `site.published` on the folder (`"built": true`, the final `url` and, for an IPFS site with a custom domain, `dnslinkRecord`), since the confirming request cannot know the IPNS name or the manifest ID. A failed build writes an audited `site.publish_failed` with `reason` (an error code, or `not_confirmed`) and `refunded`. Shredded or corrupted content and an Arweave snapshot without a root `index.html` fail at once; unreachable nodes and modes set to `off` are retried. Adapters report a failing file stream as a transport error (`unavailable`), so the build keeps the first error its plaintext streams hit and classifies that one instead. A failed republish of an IPFS site leaves the previous root pinned and its last record in place: the singleton no longer republishes a `failed` site, so the record lapses within `ipfs.ipns_lifetime_hours`, and unpublishing the site unpins the root and removes the key |
| IPNS keys (C18) | The key is generated and sealed on the site's first build and kept across republishes. Unpublish and republish keep a root pinned while another published IPFS site has the same root CID (the Kubo pin is per CID). The republish singleton imports only the keys `list_keys` does not show, stops its pass when Kubo is unreachable and counts other per-site failures. It reads each site again after publishing its record: a site unpublished meanwhile is retired again (empty-directory record, unpin, key removal), so a stale page never brings an unpublished name back; a site published with a new root meanwhile gets that root. A build that finds its site superseded or unpublished after pinning unpins its root unless the site still serves that root, and retires an unpublished site's name. Residual race: a root shared by two sites can be unpinned by one site's release while the other site's build, still `building`, is about to publish it (`root_in_use` sees only published sites, and the building site records no root until it finishes); accepted for now, the next build of the affected site pins the root again |
