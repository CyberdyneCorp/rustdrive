# Tasks

## 1. Prerequisites and spikes

- [x] 1.1 Make the sites domain configuration (`sites.domain`, no default, required by the `sites` role) with the placeholder `rustdrive-sites.example` in the docs and `sites.localhost` in development and CI (streams.md open question 1); registering the real domain stays a ROADMAP follow-up that blocks production, not this phase; verify the `sites` role refuses to start without it and the decision is recorded in `docs/architecture.md` resolved questions
- [x] 1.2 Spike Rust ANS-104 crates for signing and serialization; verify by producing data items that match the ANS-104 reference vectors, and record the choice in `design.md`
- [x] 1.3 Add IPFS Cluster and arlocal services to `deploy/compose.yaml` next to the existing Kubo service, each pinned by version and digest (arlocal by its npm lockfile integrity), and pin the Kubo CLI and arlocal in `decentral.yml` with checksums, downloads kept in `.compat/` (streams.md C21); verify `docker compose up` reports them healthy and CI verifies the checksums
- [x] 1.4 Spike a streaming UnixFS builder reproducing `ipfs add --cid-version=1 --raw-leaves` (256 KiB chunks, balanced layout, 174 links, raw leaves); choose a pinned crate or a direct implementation and record the choice in `design.md`; verify against CIDs from the pinned Kubo CLI

## 2. IPFS storage

- [x] 2.1 Define `IpfsPort` and `RemotePinningPort` and implement the Kubo/Cluster adapter (`add`, `add_directory`, `pin`, `unpin`, `pin_status`, `cat_range`, key import, `name_publish`) and the Pinning Service API client over the egress guard (streams.md C5, C9); verify with integration tests against the CI Kubo and Cluster
- [x] 2.2 Implement the `ipfs.pin` job: stream ciphertext from `BlobStore`, compute the CID locally, compare, pin, record, emit `ipfs.pinned`; verify that recorded CIDs match `ipfs add --cid-version=1 --raw-leaves` on 1 KiB, 1 MiB and 100 MiB fixtures, and that a mismatch double yields `failed/cid_mismatch`
- [x] 2.3 Implement `POST/DELETE /v1/files/{id}/ipfs/pin` with `drive.storage.pin_ipfs` and write-access checks, recording pins per file version and releasing the Kubo pin only when no other file references the CID (streams.md C2, C3); verify 202, 403 (no permission, read-only access), 404 (unreadable) and unpin
- [x] 2.4 Implement `GET /v1/files/{id}/storage`; verify the pinned state for readers and 404 for non-readers
- [x] 2.5 Add the multi-node readiness check requiring IPFS Cluster, based on worker heartbeats (streams.md C7); verify that a two-worker sidecar config fails readiness
- [x] 2.6 Add a test that the bytes fetched by CID equal the ciphertext and do not contain the plaintext
- [x] 2.7 Document IPFS setup and pinning in `docs/storage/ipfs.md`
- [x] 2.8 Add `GET/PUT /v1/admin/ipfs/remote-pinning` (admin role) with the endpoint checked by the egress guard and the token sealed under the tenant KEK; verify 422 `egress_blocked` for a private endpoint, the token is never returned, and a completed pin is submitted to the remote service
- [x] 2.9 Add the `ipfs.orphan_sweep` singleton unpinning pins whose version no longer exists; verify a purged version's pin is removed and live pins stay

## 3. Arweave storage

- [x] 3.1 Define `ArweavePort` and the `credits` repository; implement the credits ledger in winston (reserve, settle, refund) charged against the installation wallet (streams.md C10–C12); verify with ledger unit tests, including a concurrent reserve that would overdraw
- [x] 3.2 Implement confirmation tokens (single-use, 10 min, bound to actor + object + params hash, stored hashed) as a shared use case (streams.md C8); verify reuse, expiry and a mismatched actor, target or parameters return 409 `confirmation_invalid`
- [x] 3.3 Implement `POST /v1/files/{id}/arweave` estimate and confirmed archive (full and anchor-only), with 402 `insufficient_credits` and 403 without `drive.storage.arweave_upload`; verify the data item tags include `Encrypted: true` and the anchor mode carries only the plaintext SHA-256, size, MIME type and time
- [x] 3.4 Implement the `arweave.poll` job, `arweave.confirmed` event, failure after the window and credit refund; verify with arlocal and an injected clock
- [x] 3.5 Report `shredded` for Arweave copies of crypto-shredded versions and return 410 on download; verify with a crypto-shred integration test
- [x] 3.6 Write audit entries for confirmations, archives and anchors; verify with audit assertions
- [x] 3.7 Document Arweave archiving, credits and the crypto-shredding answer for erasure in `docs/storage/arweave.md` and the privacy policy section in `docs/privacy.md`
- [x] 3.8 Add `rustdrive admin credits grant` (operators, audited) and `GET /v1/admin/credits` (tenant admins); verify the grant is audited, the balance and ledger are shown and non-admins get 403
- [x] 3.9 Implement the Arweave adapter's `direct` (layer-1 bundle with chunk upload, used with arlocal) and `bundler` (Turbo-compatible) transports, and the egress guard's streaming send with per-call limits (streams.md C9, C10); verify `direct` against arlocal, `bundler` against a stub, and the SSRF rules on the streaming path

## 4. Audit anchoring

- [x] 4.1 Add the anchoring setting (enable, interval) behind `drive.admin.audit`; verify 403 for non-admins and an audit entry on change
- [x] 4.2 Implement the `audit.anchor_scan` singleton and the `audit.anchor` job anchoring the newest signed checkpoint once per tenant interval, recorded in `audit_anchors` because checkpoints are append-only (streams.md C13); verify the data item has head hash and signature and no entry content, and that the item ID is recorded
- [x] 4.3 Extend `rustdrive admin audit verify` and `POST /v1/admin/audit/verify` with anchor checks that discover anchors on the gateway by tags and owner (streams.md C14); verify success, a rewritten-checkpoint failure naming the seq, an anchor still found after its local row is deleted, and `unchecked` with exit status 3 when arlocal is down
- [x] 4.4 Document anchoring and verification in `docs/audit.md`

## 5. Site publishing

- [x] 5.1 Add the `sites` and `site_snapshots` migrations and repos; verify with sqlx tests
- [x] 5.2 Implement the publish preview and confirmed publish use case with `drive.site.publish` + manage checks, unique slugs and immutable snapshots; verify 403, 409 on a duplicate slug, and that edits after publish do not change the snapshot
- [x] 5.3 Implement the `sites` role: host → slug → snapshot, decrypt-and-stream, no cookies, strict CSP, nosniff, listings off by default, SPA fallback, startup check that the sites and app domains are different registrable domains; verify with HTTP tests for headers, 404 directories and a misconfigured domain
- [x] 5.4 Implement the IPFS target (`site.build` → UnixFS DAG, pin, IPNS publish with a sealed per-site key, DNSLink record returned for a custom domain) (streams.md C17, C18); verify the IPNS name resolves to the root CID on the CI Kubo
- [x] 5.5 Implement the Arweave target (files and path manifest in one submission, credits reserved, an ArNS name recorded but not registered) (streams.md C19); verify on arlocal that `<manifest>/index.html` returns the index
- [x] 5.6 Implement unpublish for all targets (Rustdrive 404 within 60 s, IPNS name pointed at an empty directory and no longer republished, Arweave notice); verify each
- [x] 5.7 Emit `site.published` and write audit entries for publish/republish/unpublish; verify with event and audit assertions
- [x] 5.8 Document publishing, DNS setup and the permanence warning in `docs/sites.md`
- [x] 5.9 Add the `sites.ipns_republish` singleton republishing every published IPFS site and re-importing keys missing from Kubo; verify with the CI Kubo
- [x] 5.10 Exclude trashed, quarantined and infected files and shortcuts from snapshots and enforce `sites.max_files` and `sites.max_total_bytes` (streams.md C15); verify skipped files are counted in the preview and oversized publishes return 413

## 6. Web app

- [x] 6.1 Add `StorageStatusVM` with live updates from `ipfs.pinned` and `arweave.confirmed`; verify with Vitest using a fake `ChangeFeed`
- [x] 6.2 Add `ArchiveDialogVM` and its view (cost, mode, permanence notice, confirm); verify no archive call is made before confirmation and actions are hidden without permissions
- [x] 6.3 Add `PublishDialogVM` and its view (target, slug, domain, SPA fallback, server preview, typed slug for Arweave); verify the confirm button stays disabled until the slug matches
- [x] 6.4 Add `SitesListVM` and its view with republish and unpublish; verify with Testing Library
- [x] 6.5 Regenerate the OpenAPI client and run `svelte-check`; verify CI passes

## 7. Exit gate

- [x] 7.1 Verify in CI that pinned CIDs match Kubo's for the fixture set
- [x] 7.2 Verify in CI that Arweave archive, anchor-only, audit anchoring and Arweave site publishing pass against arlocal
- Moved to `verification-backlog` 1.3: 7.3 Run Playwright flows: pin a file and see the CID; archive with the cost dialog; publish a folder to the Rustdrive target and load the site on the sites domain without app cookies; unpublish it
- [x] 7.4 Run `openspec validate phase-6-decentralized-publishing --strict`, `cargo clippy -D warnings` and the full test suite; verify they are green
- [x] 7.5 Verify the plaintext boundary: plaintext reaches IPFS or Arweave only through a redeemed `site.publish` confirmation, pins and full archives equal the ciphertext, anchor-only items hold no file bytes, `scripts/check_plaintext_boundary.py` passes, and `docs/privacy.md` documents crypto-shredding for permanent copies
- [x] 7.6 Remove the phase-6 `NotWired` accessor defaults (and phase 5's if still present); verify the workspace builds without them
