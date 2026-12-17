# Proposal

Backlog item "Thumbnails and previews" ([ROADMAP.md](../../../ROADMAP.md#backlog-not-scheduled)). A product change after phase 9, like `quotas-usage-metering` and `retention-legal-hold-worm`: no new phase row. It builds on phase 1's encryption and job queue, phase 7's blob GC, phase 8's table manifest and the deletion-path register that legal holds introduced.

## Why

The grid view shows the same icon for every photo, so people open files one by one to find the right one. The web preview downloads the whole original (up to 25 MiB for an image) and shows nothing for larger ones, and the terminal app shows nothing above 8 MiB. A small picture per file fixes all three, but making one means decoding files that strangers may have written, which is a classic way into a server.

## What Changes

**Release 1: pictures**

- **Thumbnails** of JPEG, PNG, WebP and GIF (first frame): one JPEG per content, at most 512 pixels on the longer side, upright and without the original's metadata.
- **Made the first time somebody looks**, by a background job. Uploads do no extra work, and files stored before the upgrade need no backfill.
- **Decoded in a sandbox**: pure-Rust decoders compiled to WebAssembly, with no access to files, network, database or keys, and fixed limits on size, pixels, memory and time. It runs inside the worker that exists today: no new container, so the single-server Coolify installation needs nothing.
- **Protected like the content**: encrypted with the tenant's keys, shown only to people who may read the file, destroyed when the content's key is destroyed, deleted with the content.
- **Shown** in the web grid, the web preview (at once, and instead of an original that is too large), the public share-link page and the terminal preview.
- A switch to turn it off and an operator command to delete every thumbnail.

**Release 2: PDF first page**, after a check against a set of real PDFs.

## Non-goals

- HEIC (iPhone photos), until the patent question is answered (design TH2). Video frames, Office documents, SVG, RAW, TIFF and AVIF.
- A second, larger preview size; animated thumbnails; previews of every PDF page.
- Making thumbnails ahead of time, at upload or in bulk.
- Thumbnails of old versions, of published sites, or through S3, WebDAV, MCP or the user CLI.
- Virus scanning of ordinary uploads. Only file-request uploads are scanned today; the sandbox, not the scanner, is what protects the server here.
- A per-tenant or per-folder switch, and custom thumbnails uploaded by clients.

## Capabilities

### New Capabilities

- `thumbnails`: formats and output, when they are made, access, containment of hostile files, failures, encryption, lifetime, share links, quota, turning off and purging.
- `web-thumbnails`: the grid, the preview and the public link page; accessibility.

### Modified Capabilities

- `share-links`: what counts as a download.
- `tui`: the preview uses the thumbnail where it shows nothing today.
- `web-drive-browser`: grid tiles show the thumbnail instead of the icon.

## Impact

- New adapter `crates/adapters/thumbnails-wasmtime` and its WebAssembly guest, built outside the workspace like the hook examples; `wasmtime` moves to its long-term-support line (design TH4), which also affects the `hooks` role.
- `crates/application`: port `ThumbnailRenderer`, `usecases/thumbnails/**`, the `thumbnail` job, `content/accounting.rs`, blob GC, key shredding. `crates/adapters/postgres`: `ThumbnailRepo`, manifest rule. Shard migration `1500`.
- REST (two routes, one field), OpenAPI, client, TUI, web; `deploy/image/Dockerfile`; CI; metrics contract and dashboard.
- Docs: `docs/thumbnails.md` (new), `docs/api/{files,share-links}.md`, operations, privacy, keys, quotas, retention, `docs/ops/{gc,upgrades,coolify}.md`, architecture, ROADMAP.
- No change for upload speed, stored originals or existing API clients.
