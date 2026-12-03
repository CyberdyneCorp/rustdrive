# Tasks

## 1. Prerequisites and spikes

- [ ] 1.1 Confirm the sites domain is chosen and registered (ROADMAP follow-up); verify the decision is recorded in `docs/architecture.md` resolved questions
- [ ] 1.2 Spike Rust ANS-104 crates for signing and serialization; verify by producing data items that match the ANS-104 reference vectors, and record the choice in `design.md`
- [ ] 1.3 Add Kubo, IPFS Cluster and arlocal services to `deploy/compose.yaml` with pinned images; verify `docker compose up` reports them healthy

## 2. IPFS storage

- [ ] 2.1 Define `IpfsPort` and implement the Kubo/Cluster adapter (`add_stream`, `pin`, `unpin`, `pin_status`, `remote_pin`); verify with integration tests against the compose Kubo
- [ ] 2.2 Implement the `ipfs.pin` job: stream ciphertext from `BlobStore`, compute the CID locally, compare, pin, record, emit `ipfs.pinned`; verify that recorded CIDs match `ipfs add --cid-version=1 --raw-leaves` on 1 KiB, 1 MiB and 100 MiB fixtures, and that a mismatch double yields `failed/cid_mismatch`
- [ ] 2.3 Implement `POST/DELETE /v1/files/{id}/ipfs/pin` with `storage.pin_ipfs` and write-access checks; verify 202, 403 (no permission, read-only access) and unpin
- [ ] 2.4 Implement `GET /v1/files/{id}/storage`; verify the pinned state for readers and 404 for non-readers
- [ ] 2.5 Add the multi-node readiness check requiring IPFS Cluster; verify that a two-worker sidecar config fails readiness
- [ ] 2.6 Add a test that the bytes fetched by CID equal the ciphertext and do not contain the plaintext
- [ ] 2.7 Document IPFS setup and pinning in `docs/storage/ipfs.md`

## 3. Arweave storage

- [ ] 3.1 Define `ArweavePort` and `CreditsPort`; implement the bundler adapter and the credits ledger; verify against arlocal and with ledger unit tests
- [ ] 3.2 Implement confirmation tokens (single-use, 10 min, bound to actor + object + params hash, stored hashed) as a shared use case; verify reuse and expiry return 409
- [ ] 3.3 Implement `POST /v1/files/{id}/arweave` estimate and confirmed archive (full and anchor-only), with 402 on insufficient credits and 403 without `storage.arweave_upload`; verify the data item tags include `Encrypted: true` and the anchor mode carries no file bytes
- [ ] 3.4 Implement the `arweave.poll` job, `arweave.confirmed` event, failure after the window and credit refund; verify with arlocal and an injected clock
- [ ] 3.5 Report `shredded` for Arweave copies of crypto-shredded versions and return 410 on download; verify with a crypto-shred integration test
- [ ] 3.6 Write audit entries for confirmations, archives and anchors; verify with audit assertions
- [ ] 3.7 Document Arweave archiving, credits and the crypto-shredding answer for erasure in `docs/storage/arweave.md` and the privacy policy section in `docs/privacy.md`

## 4. Audit anchoring

- [ ] 4.1 Add the anchoring setting (enable, interval) behind `drive.admin.audit`; verify 403 for non-admins and an audit entry on change
- [ ] 4.2 Implement the `audit.anchor` job after each signed checkpoint; verify the data item has head hash and signature and no entry content, and that the transaction ID is recorded
- [ ] 4.3 Extend `rustdrive admin audit verify` and `POST /v1/admin/audit/verify` with anchor checks; verify success, a rewritten-checkpoint failure naming the seq, and `unchecked` with exit status 3 when arlocal is down
- [ ] 4.4 Document anchoring and verification in `docs/admin/audit.md`

## 5. Site publishing

- [ ] 5.1 Add the `sites` and `site_snapshots` migrations and repos; verify with sqlx tests
- [ ] 5.2 Implement the publish preview and confirmed publish use case with `site.publish` + manage checks, unique slugs and immutable snapshots; verify 403, 409 on a duplicate slug, and that edits after publish do not change the snapshot
- [ ] 5.3 Implement the `sites` role: host → slug → snapshot, decrypt-and-stream, no cookies, strict CSP, nosniff, listings off by default, SPA fallback, startup check that the sites and app domains are different registrable domains; verify with HTTP tests for headers, 404 directories and a misconfigured domain
- [ ] 5.4 Implement the IPFS target (`site.build` → UnixFS DAG, pin, IPNS publish, DNSLink record returned); verify the IPNS name resolves to the root CID on the compose Kubo
- [ ] 5.5 Implement the Arweave target (per-file upload, path manifest, optional ArNS); verify on arlocal that `<manifest>/index.html` returns the index
- [ ] 5.6 Implement unpublish for all targets (Rustdrive 404 within 60 s, IPNS pointer removed, Arweave notice); verify each
- [ ] 5.7 Emit `site.published` and write audit entries for publish/republish/unpublish; verify with event and audit assertions
- [ ] 5.8 Document publishing, DNS setup and the permanence warning in `docs/sites.md`

## 6. Web app

- [ ] 6.1 Add `StorageStatusVM` with live updates from `ipfs.pinned` and `arweave.confirmed`; verify with Vitest using a fake `ChangeFeed`
- [ ] 6.2 Add `ArchiveDialogVM` and its view (cost, mode, permanence notice, confirm); verify no archive call is made before confirmation and actions are hidden without permissions
- [ ] 6.3 Add `PublishDialogVM` and its view (target, slug, domain, SPA fallback, server preview, typed slug for Arweave); verify the confirm button stays disabled until the slug matches
- [ ] 6.4 Add `SitesListVM` and its view with republish and unpublish; verify with Testing Library
- [ ] 6.5 Regenerate the OpenAPI client and run `svelte-check`; verify CI passes

## 7. Exit gate

- [ ] 7.1 Verify in CI that pinned CIDs match Kubo's for the fixture set
- [ ] 7.2 Verify in CI that Arweave archive, anchor-only, audit anchoring and Arweave site publishing pass against arlocal
- [ ] 7.3 Run Playwright flows: pin a file and see the CID; archive with the cost dialog; publish a folder to the Rustdrive target and load the site on the sites domain without app cookies; unpublish it
- [ ] 7.4 Run `openspec validate phase-6-decentralized-publishing --strict`, `cargo clippy -D warnings` and the full test suite; verify they are green
