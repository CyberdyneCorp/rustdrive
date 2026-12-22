# Tasks

Release 1 is groups 1 to 6, release 2 group 7. **Wave A:** groups 1 and 2 in parallel (1 owns the sandbox and the build, 2 the schema, domain and ports). **Wave B:** group 3. **Wave C:** group 4, whose OpenAPI (4.1) is committed first; then 5a (web) and 5b (TUI) in parallel with the rest of 4. **Wave D:** group 6. Group 7 starts after the owner's go. Every function stays within cognitive complexity 15 (backend) or 12 (frontend).

## 1. Sandbox and decoders

- [x] 1.1 Move `wasmtime` and `wasmtime-wasi` to the 48 LTS line (TH4); verify the hook sandbox, pipeline and crash tests pass unchanged, and `scripts/check_advisories.py` lists no open wasmtime advisory (48.0.11 in PR #99, 48.0.12 in PR #100)
- [x] 1.2 Guest crate outside the workspace with its own lock file: JPEG, PNG, WebP and GIF by signature, header check, orientation, sRGB, white background, 512 px JPEG; verify the built module has zero imports, and golden tests for each format, all eight orientations, a Display P3 and a CMYK JPEG, transparency, a picture smaller than 512 px, and an output without EXIF or GPS
- [x] 1.3 Adapter `thumbnails-wasmtime` implementing `ThumbnailRenderer`: fresh instance per file, memory and time limits, streamed input, checked output; verify one test per limit, a module that loops forever stopped within a second of its deadline, a module that returns junk refused, and 500 mutated and truncated samples that each end in a picture or a reason
- [x] 1.4 Measure the table of the design in the Coolify image limited to 2 CPUs; verify the results in `docs/ops/reference-runs/`, and that a 12 MP JPEG takes under 1 s, or revisit TH6 with the owner
- [x] 1.5 Build: `build.rs` embeds the module, the Dockerfile and CI build it, an image without it fails to build; `scripts/check_advisories.py` covers the guest's lock file; verify both image architectures make a thumbnail, and a plain `cargo build` starts with thumbnails off and a log line
- [x] 1.6 Docs: `docs/thumbnails.md` (formats, limits, the sandbox and what it does not protect against), `docs/ci.md`

## 2. Schema, domain and ports

- [x] 2.1 Migration 1500 with the `thumbnails` table (foreign keys without cascade); verify a migration test on a populated database and a second run that applies nothing
- [x] 2.2 Manifest rule; verify `move_manifest.rs` and `online_schema.rs` pass, and fail with the rule removed
- [x] 2.3 Domain: states, reasons, which files qualify, `ErrorCode::NoThumbnail`, the event `thumbnails.purged` (hidden, audited); verify table tests, including a generic type with an image extension, an SVG named `.png` and the size limit
- [x] 2.4 `ThumbnailRepo` and `ThumbnailRenderer` ports, fakes, Postgres adapter with `.sqlx` entries; verify one shared test suite gives the same answers on the fake and Postgres
- [x] 2.5 Configuration `thumbnails.*` with bounds; verify config tests for defaults and refusals
- [x] 2.6 Docs: settings in `docs/operations.md`, the migration in `docs/ops/upgrades.md`

## 3. Making, keeping and dropping

- [x] 3.1 Request use case (access through `download`, hit, pending, none, one queued job per content); verify it is 404 and audited without access, 410 after a shred, not found while quarantined and served once released, and that two requests queue one job
- [x] 3.2 The `thumbnail` job: stream, decode, encrypt, store, commit under the locks of TH8; recorded refusals, the last attempt that only records, the hour's wait, cleanup of old job rows; verify with fakes each outcome, no second decode of a refused file, a retry after a new decoder version, and two copies of a file sharing one thumbnail
- [x] 3.3 `drop_thumbnails` in `content/accounting.rs`, called by the blob shred and GC; verify both leave no row and no readable key, rotation re-wraps thumbnails, a confidential source's thumbnail has no locator, and usage counters do not change
- [x] 3.4 Races (Postgres): a blob shred, a tenant shred and a version delete with GC, each while the job is between decode and commit; verify no readable thumbnail remains in any order
- [x] 3.5 Legal holds: a held version keeps its thumbnail through GC, a refused shred changes none, a purge is allowed; verify in the path sweep (3.6)
- [x] 3.6 `scripts/deletion_paths.toml` (P15 and P18 extended, P32, P33), `drop_thumbnails` added to what `check_deletion_paths.py` finds; verify its unit tests fail on an unregistered call, and `deletion_paths.rs` has a case per new row
- [x] 3.7 `rustdrive admin thumbnails purge [--tenant]`; verify a resumed purge, the audit entry, and that a later view makes the picture again
- [x] 3.8 Metrics contract, recording and a dashboard row; verify the contract and scrape tests
- [x] 3.9 Docs: `docs/keys.md`, `docs/privacy.md`, `docs/retention.md`, `docs/quotas.md`, `docs/ops/gc.md`

## 4. REST

- [x] 4.1 `GET /v1/files/{id}/thumbnail`, `hasThumbnail` on files, OpenAPI and the Rust client; verify route tests for 200, 202 with `Retry-After`, 304 without a storage read, 403, 404 (both kinds) and 410, the headers of TH9, the authz matrix and the isolation sweep
- [x] 4.2 `GET /v1/s/{token}/thumbnail` and `hasThumbnail` on public nodes; verify password, expiry, outside the subtree, a lost creator, `no-store`, no thumbnail on a capped link, and an unchanged download count and audit log after a view
- [x] 4.3 Verify that the feed, SSE and webhooks carry nothing about thumbnails, and that S3 and WebDAV listings are unchanged
- [x] 4.4 Docs: `docs/api/files.md`, `docs/api/share-links.md`

## 5. Web and TUI

- [x] 5.1 (5a) Web: a thumbnail service and `ThumbnailsVM` (visible tiles, six at a time, waiting and giving up, `blob:` URLs released); verify with fake timers and services, including a folder left while requests run
- [x] 5.2 (5a) Web: grid tile, preview placeholder and over-limit picture, public link page; verify Testing Library tests for empty `alt`, unchanged accessible names, the icon on failure and no layout shift, and an axe check of the grid
- [x] 5.3 (5a) Playwright stack flow: upload a photo, open the grid, see the picture; a public link with and without a cap; verify in the web stack job
- [x] 5.4 (5b) TUI preview: the thumbnail for large, WebP and GIF files; verify replay snapshots with cells, with `--images off`, and for a file that has none
- [x] 5.5 Docs: `docs/tui.md`, README screenshot

## 6. Release 1 gate

- [x] 6.1 Fenced and online moves of a tenant with ready, refused and pending thumbnails; verify checksums, pictures served and a shred dropping them on the destination, and the departed purge finishing
- [ ] 6.2 Load: an upload benchmark with and without the feature, and a folder of 500 photos opened during a virus scan and webhook deliveries; verify uploads within 2 % and no other job kind waiting longer than before, recorded in `docs/ops/reference-runs/`. Run once on 19 December 2026 ([results](../../../docs/ops/reference-runs/thumbnails-load-2026-12-19-6ac14278/results.md)): no cost seen, but rounds spread 2.1 to 4.6 s on a shared laptop, too wide to show 2 %, and `virus_scan` waited longer in one of three rounds. Open until repeated on a quiet 2-CPU amd64 host
- [x] 6.3 Small installation: the Coolify compose file unchanged, started from the new image; verify a photo's thumbnail, the off switch and the purge, and document memory in `docs/ops/coolify.md`
- [x] 6.4 `docs/architecture.md` (decision log, data model, risk register) and ROADMAP (backlog item, capability map); formatting, lints, complexity, all tests and gates, and `openspec validate --all --strict` pass

## 7. Release 2: PDF first page

- [ ] 7.1 Run the renderer, in the sandbox with release 1's limits, over at least 500 public PDFs (office exports, scans, forms, encrypted, damaged); verify a results table in this design with the share rendered, timed out and visibly wrong, and record the owner's go or no-go. On no-go, move this group and the PDF requirement to their own change
- [ ] 7.2 PDF in the guest (first page, no external resources, encrypted files refused) with a new decoder version, so PDFs refused before are tried again; verify golden tests and the slow file of the design ending as `timeout`
- [ ] 7.3 Verify web, TUI and link tests with a PDF, and the memory and time figures again; docs, lints and `openspec validate --all --strict` pass
