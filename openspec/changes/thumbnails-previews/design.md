# Design

## Context

Read at `acf99d6f` (main plus the retention work of PR #98). Paths are under `crates/` unless they start with another directory; `app` stands for `application/src`, `pg` for `adapters/postgres/src`.

- **No thumbnail exists.** The grid draws a type icon (`web/src/lib/views/drive/DriveItems.svelte:177`). The web preview downloads the whole original, images up to 25 MiB (`web/src/lib/models/preview/previewType.ts:18`), through `fetch`, because the bearer token cannot go in an `<img>` address (`content.ts:34`), and shows it from a `blob:` URL. The TUI shows PNG and JPEG up to 8 MiB (`tui/src/screens/preview.rs:24`).
- **The small installation is one process.** Coolify runs `api,worker,s3,dav` in one container, with a read-only disk and the KMS master key mounted (`deploy/compose.coolify.yaml:123`, `:154`). It has no `hooks` role. A decoder bug in that process would be next to every key.
- **The hook sandbox** is a separate role for tenants' own components. It reads at most 16 MiB, has 64 MiB of memory, and returns metadata, labels and annotations, never bytes (`docs/hooks.md:76`, `:80`, host functions above).
- **Blobs.** Identical content in a tenant is one row and one object, with a reference count (`migrations/0004_blobs.sql`). The count changes only in `app/content/accounting.rs`; CI enforces it. GC deletes the object and the row after the grace period (`app/content/gc/sweep.rs:189`), and only in `enforce` mode; the default is `dry_run`. Reconcile removes objects below `t/{tenant}/` that no row names. Key rotation re-wraps every active blob.
- **Confidential folders** use a random key and no dedup locator (`app/content/keys.rs:394`, `:416`); elsewhere a small upload's key derives from its content.
- **Shredding** destroys one blob's wrapped key (`app/usecases/keys/shred.rs:70`) or every tenant key.
- **Quarantine** applies to file-request uploads only (`app/usecases/file_requests/upload.rs:354`). A quarantined node is missing from every ordinary lookup (`pg/nodes.rs:356`). Ordinary uploads are never virus-scanned.
- **Downloads.** `locate` checks read access and fails with 410 for shredded content (`app/usecases/download/mod.rs:86`). Responses are `private, no-cache` with the version as `ETag` (`interfaces/http/src/routes/content.rs:91`), through links `no-store`. A signed-in download is not audited, only a refused one. A download through a link is audited and counts toward its cap (`app/usecases/links/public.rs:139`, `:145`). **There is no "download disabled" link**, only a cap.
- **Quota** counts versions, not blobs ([quotas](../../../docs/quotas.md#what-counts)). "Physical bytes" sums all active blobs (`pg/usage_reconcile.rs:126`).
- **Jobs** run 4 at a time per worker, polled every second, with a cluster-wide cap per kind. Nothing deletes finished job rows.

Architecture decisions relied on: D1 (ports), D2 and D3 (blobs), D4 (one binary), D6 (jobs), D8 (encryption, shredding), D9 (events), D10 and D11 (TUI, web).

### What was measured

A throwaway prototype, not in the repository: the recommended decoders compiled to a WebAssembly module with **zero imports**, run by the repository's wasmtime (49.0.7) on an Apple-silicon laptop. Decode, shrink to 512 px and encode, one thread. A small server will be slower, so task 1.4 repeats it there.

| Source | Time | Sandbox memory |
| --- | --- | --- |
| JPEG 12 MP (3 MB) / 24 MP / 48 MP | 0.18 s / 0.34 s / 0.68 s | 43 / 83 / 168 MiB |
| JPEG 48 MP, progressive | 1.3 s | 305 MiB |
| PNG 12 MP (25 MB); screenshot | 0.14 s; 0.03 s | 62; 12 MiB |
| WebP 12 MP; GIF animation | 0.54 s; 0.01 s | 64; 5 MiB |
| PNG bomb, 30,000 × 30,000 in 0.9 MB | stopped in under 1 ms | 2 MiB |
| PDF, 3 real documents (0.3 to 6.6 MB) | about 0.02 s | 8 to 18 MiB |
| PDF with 200,000 points (3 MB) | **42 s** | 115 MiB |
| HEIC 12 MP | 0.9 s | 150 MiB |

Thumbnails came to 8 to 37 KB for pictures and up to 75 KB for a dense form. At 512 px the larger print of a PDF page is readable.

## Goals / Non-Goals

**Goals:** a useful grid within seconds of opening a folder; a hostile file costs at most its time and memory limits; every guarantee about content (access, shredding, deletion, holds) covers its thumbnail without a second set of rules.

**Non-Goals:** see the proposal.

## Decisions

Each decision states the recommended answer. **[Owner]** marks those only the product owner can make; they are listed again under [Questions for the owner](#questions-for-the-owner).

### TH1. Pictures first, PDF second, the rest left out [Owner]

| Format | Answer | Why |
| --- | --- | --- |
| JPEG, PNG, WebP, GIF (first frame) | Release 1 | Most photos and screenshots; mature pure-Rust decoders |
| PDF, first page | Release 2 | Works in the same sandbox, but the renderer is young and its own README says crafted files can still cause timeouts and memory exhaustion. The limits contain that; the failure rate on real files decides (task 7.1) |
| HEIC | Not now | Patents and immature decoders (TH2) |
| Video frame | No | Needs FFmpeg: a large C code base, and the HEVC patents again |
| Office | No | Needs LibreOffice: a very large dependency that also runs document logic, in a separate container |
| SVG | No | Active content; the web preview refuses it too |
| TIFF, AVIF, RAW, BMP | No | Rare here; can be added one by one |

*Alternative:* pictures and PDF together. The code cost is small (the module grows from 0.9 to 6 MB), so this is reasonable if PDFs are most of what your people store; it delays the pictures by the check.

### TH2. No HEIC until the patent question is answered [Owner]
HEIC pictures use the HEVC video codec, whose patents are licensed by pools ([Access Advance](https://accessadvance.com/), which also took over the [Via LA program](https://www.via-la.com/licensing-programs/hevc-vvc/)). An open-source licence on a decoder does not cover them, and whether a self-hosted product needs a licence is a question for a lawyer, not for this document. The decoders are not ready either:

| Library | Licence | State |
| --- | --- | --- |
| `heic-decoder` 0.1.1 | MIT or Apache-2.0 | First published October 2026, last push November. Decoded the sample in the sandbox |
| `heic` 0.2.1 | AGPL-3.0 or commercial | Active; AGPL does not fit a proprietary product |
| `libheif` (C++) | LGPL, with codec plug-ins | Active, with a run of memory-safety CVEs in 2026, such as [CVE-2026-47178](https://www.sentinelone.com/vulnerability-database/cve-2026-47178/) |

Such files keep their icon. If the answer is favourable, HEIC is one more decoder in the same sandbox.

### TH3. One JPEG of at most 512 pixels
One size, longer side 512 px, never enlarged, quality 80, converted to sRGB, transparency on white, turned upright by the EXIF orientation. Only pixels are written, so camera data and GPS position do not carry over. 512 px is sharp on a 12 rem tile on a high-density screen and useful in the preview. JPEG because every client shows it, the TUI included, and the pure-Rust WebP encoder is lossless only.
*Alternatives:* 256 px (blurry on such screens); a second size of about 1,600 px for the preview pane (five to ten times the storage, and the browser already shows most originals). The table's key includes the size, so one can be added later.

### TH4. Untrusted files are decoded in a WebAssembly sandbox inside the worker

| Option | If a decoder is exploited | Limits | Cost |
| --- | --- | --- | --- |
| Pure Rust in the worker process | Memory safety helps, but the crates use some `unsafe`, and the process holds every key | None that is reliable: a running decode cannot be stopped, and an allocation failure ends the process | Lowest |
| Own process with seccomp and resource limits | Contained, if the filter is right | Good | Linux-only, `unsafe` code (the workspace denies it), different behavior on developers' machines |
| Own container (libvips, imgproxy) | Contained by the network | Good | A new service on every installation, C libraries with frequent CVEs, plaintext sent over the network |
| The `hooks` role as it is | Contained | Too small for photos, and it cannot return bytes | Coolify does not run it; tenant code and product code would share one protocol |
| **Pure-Rust decoders compiled to WebAssembly, run by wasmtime in the worker** | Needs a decoder bug **and** a sandbox escape | Exact memory cap, time limit that stops any loop, same on every platform | 1.5 to 3 times the CPU time of native code (measured); one more build step |

**Recommended: the last.** The module imports nothing: no files, network, clock or random numbers. It receives the bytes and a target size and returns a JPEG or a refusal code. Each decode gets a fresh instance, dropped afterwards, so nothing carries over from one tenant's file to the next. The host treats the result as untrusted too: at most 256 KiB, a JPEG signature and sane dimensions, or it is refused.

The hook sandbox is a separate process because tenants choose its code. Here the code is ours and only the data is hostile, so the risk is smaller and one process is acceptable. A `ThumbnailRenderer` port leaves room to move it out later.

**Libraries** (crates.io, GitHub and the RustSec database, checked 2026-12-16):

| Library | Licence | Maintenance | Advisories |
| --- | --- | --- | --- |
| `image` 0.25.10 (default features off) | MIT or Apache-2.0 | image-rs, two maintainers, last push November 2026 | Two, both fixed by 2020 |
| `zune-jpeg` 0.5.17 | MIT, Apache-2.0 or Zlib | Released 2026-12-16 | None |
| `png` 0.18.1, `image-webp` 0.2.5, `gif` 0.14.2 | MIT or Apache-2.0 | image-rs; February, December and April 2026 | None |
| `hayro` 0.10.0 (release 2) | Apache-2.0 or MIT | Mostly one author, since April 2025; released 2026-12-07; the crate itself forbids `unsafe` | None |
| `wasmtime` | Apache-2.0 with LLVM exception | Bytecode Alliance | Many in 2026, see below |

Release 1's module pulls in 24 crates, all MIT, Apache-2.0, BSD or Zlib.

**Upgrade wasmtime first.** The pinned 49.0.7 (`Cargo.toml:144`) has six open advisories and no fix on its line: [RUSTSEC-2026-0634](https://rustsec.org/advisories/RUSTSEC-2026-0634.html), -0635, -0636, -0640, -0641 and -0643. That matters today for the `hooks` role, which runs tenants' code. **Recommended:** 48.0.11. It has the fixes, is a [long-term-support release](https://github.com/bytecodealliance/wasmtime/blob/main/docs/stability-release.md) (24 months; ordinary releases get 2), and needs Rust 1.95, within the workspace's 1.96; 50 and 51 need 1.97. CI has no advisory check, so group 1 adds one for the decoder's lock file and wasmtime.

**Build.** The guest is a crate outside the workspace, with its own lock file. `build.rs` embeds the module named by an environment variable, which the image and CI set, so the product stays one binary. Without it (a plain `cargo build`) thumbnails are off and startup says so.

### TH5. Limits and what happens on failure

| Limit | Default | Setting |
| --- | --- | --- |
| File size | 64 MiB | `thumbnails.max_source_bytes` |
| Pixels, checked from the header before anything is decoded | 50 million | `thumbnails.max_pixels` |
| Sandbox memory, the file included | 256 MiB | `thumbnails.memory_bytes` |
| Time per decode | 10 s | `thumbnails.timeout_ms` |
| Decodes at once, per shard | 2 | `jobs.kinds.thumbnail.max_running` |

The format is decided from the file's first bytes, never from its name or declared type.

- **The file's fault** (not a picture, damaged, over a limit, the decoder crashed): recorded as `refused` with a reason, and not tried again until a release with a newer decoder. Without the record, one bad file would cost a decode at every view.
- **Not the file's fault** (storage down, worker lost) **or a timeout**: the job has three attempts. The last one only records the failure and decodes nothing, so a file that kills workers cannot do it forever. It may be tried again after an hour.
- The user sees the type icon in both cases. Logs carry the blob ID and the reason, never a file name or content.

### TH6. Made on first view, by a job [Owner]
`GET …/thumbnail` answers with the picture if there is one. Otherwise it queues a `thumbnail` job, one per content at a time, and answers `202` with `Retry-After: 1`.

This one path covers new files, old files and restored versions: **no backfill, no work at upload, and nothing spent on files nobody looks at**, such as backups sent over S3. The cost: the first time a folder is opened, its pictures fill in over some seconds. By the measurements, 50 photos take about 5 s on the laptop; expect two to four times that on a small server.

*Alternatives:* a job after each upload (instant later, but decodes every file, and still needs a backfill for old ones); both (two paths to keep right). Making them at upload can be added as one line that queues the same job.

Clients need no list of formats: files carry `hasThumbnail`, true when the feature is on and the declared type (or, for a generic type, the extension) and the size qualify. It is worked out from the row already read and promises an attempt, not a result.

**Quarantine.** A quarantined file cannot be looked up, so it cannot be asked for. It is first decoded after its scan passes; an infected one never is.

### TH7. A thumbnail is an ordinary blob, tied to its source
`thumbnails(tenant_id, source_blob_id, size, state, blob_id, width, height, reason, decoder_version, retry_at, created_at)`, with the first three as key. The picture is a row in `blobs` with its own object: random key, random name, no dedup locator. So encryption, rotation, GC, reconcile and tenant moves work as they are.

- **Dedup** follows from the key: copies, restored versions and identical uploads share one thumbnail.
- **Confidential folders [Owner].** Their content is never deduplicated, so their thumbnails are not shared either, and nothing about equality leaks. **Recommended:** make thumbnails there too, since protection is the same. *Alternative:* none, for an organization that wants no derived copy; the person then sees icons.
- **What storage reveals:** to someone who can list the bucket, one more small random object per viewed picture.

*Alternatives:* bytes in PostgreSQL (simplest deletion, but gigabytes in every backup, replica and online move, and D2 keeps bytes out of the database); a key derived from the source's key (free shredding, but a second object layout that GC, reconcile and rotation must learn).

### TH8. One function ends a thumbnail: `drop_thumbnails`
In `content/accounting.rs`, beside the other reference changes: for the given source blobs it destroys each thumbnail's key, releases its one reference and deletes the `thumbnails` row. The picture is unreadable at once; ordinary GC removes the object after the grace period. It is called, in the same transaction, when

1. **the source's key is shredded.** Shredding the whole tenant needs no call: the thumbnail's key is wrapped by the same tenant key;
2. **GC deletes the source's row**, so a thumbnail lives as long as its content, the grace period included. The foreign key has no cascade, so a forgotten call fails loudly;
3. **an operator purges** thumbnails (TH12).

**The race that matters:** content shredded while its thumbnail is being made. The job's commit locks the source's blob row and its tenant-key row, and stores the result only if the source is active and still referenced and that key is not destroyed. Otherwise a picture of shredded content would be saved under the tenant's new key. The shred, for its part, drops whatever was committed before it.

**Legal holds and retention.** Thumbnails are derived, not evidence. A held version keeps its blob referenced, so its thumbnail stays by itself. A shred of held content is refused before any thumbnail is touched. A purge may delete the thumbnail of held content: the content stays, and the thumbnail can be made again. The database triggers judge blobs that a version uses, which a thumbnail never is (`migrations/1401_retention_guards.sql`). WORM will not lock thumbnails.

**Deletion paths**, to register in `scripts/deletion_paths.toml`; `drop_thumbnails` joins the calls that `check_deletion_paths.py` looks for:

| # | Path | Gate |
| --- | --- | --- |
| P15 (extended) | Crypto-shred one blob, with its thumbnails | refuse, before anything changes |
| P18 (extended) | Blob GC, dropping the thumbnails of the row it deletes | allow: no version uses the source |
| P32 | Operator purge of thumbnails | allow: derived copies only |
| P33 | A thumbnail's object removed when its commit fails | allow: never committed |

### TH9. Same access as the content; browser copies are checked every time
`GET /v1/files/{id}/thumbnail` needs the read scope and read access to the file, through the same `locate` as a download: 404 without access (audited as a denial), 410 `content_destroyed` after a shred, the same behavior in the trash. It shows the current version. A readable file without a thumbnail answers `404 no_thumbnail`.

Headers: `image/jpeg`, `nosniff`, `private, no-cache`, and an `ETag` from the version and size, so a revoked person loses access at the next request and an unchanged picture costs a `304` without reading storage. The tag is not made from the blob, which would show that two files are identical.

Ordinary views are not audited, like ordinary downloads today. Feed, webhooks and SSE say nothing about thumbnails.

### TH10. Share links: thumbnails without a cap, none with one [Owner]
`GET /v1/s/{token}/thumbnail?nodeId=` uses the link's own checks (password, expiry, subtree, creator's access) and answers `no-store`.

- **A link with a download cap shows no thumbnails.** A 512-pixel picture of a scanned page or a photo is a usable copy, and it would not count.
- **Otherwise they are shown**, and a view neither counts as a download nor adds an audit entry; opening a folder of 100 photos would write 100.

*Alternatives:* none on any link (safest, and the folder page stays a list of names); audit each view.

### TH11. Not charged to the quota [Owner]
**Recommended:** not counted: people did not upload them, they are about 1 % of a photo's size, and a view should not fill someone's quota. Nothing needs building, since the quota counts versions. The operators' "physical bytes" figure includes them, because the disk does.
*Alternative:* charge the uploader; their usage would then change when somebody else looks.

### TH12. On by default, with an off switch and a purge [Owner]
`thumbnails.enabled` is true by default, after an upgrade too. Off means: `hasThumbnail` is false, the routes answer `no_thumbnail`, nothing is queued. Stored thumbnails stay until their content goes, or until `rustdrive admin thumbnails purge [--tenant <org>]`, which drops them in batches and writes an audited, hidden `thumbnails.purged`. Purging while on is also how to have them made again.
*Alternative:* off by default, so that decoding starts only when an operator asks; safer, but few would find it.

### TH13. Load and the small installation
- **Uploads:** no new statement, so no added latency.
- **Worker:** two decodes at most use half of the four job slots, so scans, webhooks and hooks keep running. The worst case is 512 MiB of extra memory for seconds; a 12 MP photo needs about 45 MiB. `docs/ops/coolify.md` says how to lower it to one at a time, and to turn it off.
- **API:** one small request per visible tile. The decrypted picture is at most 256 KiB.
- **Abuse:** somebody who uploads and opens many slow files can delay other people's thumbnails by up to 10 s per file, but no other kind of job.
- **Job rows:** finished jobs are never deleted today, and this adds one per picture. The job's commit also deletes up to 100 of the tenant's succeeded `thumbnail` jobs older than a day.

Metrics, declared in the contract first: `rustdrive_thumbnails_made_total{outcome}` (`ready`, `unsupported`, `damaged`, `too_large`, `memory`, `timeout`, `crashed`, `error`), `rustdrive_thumbnail_duration_seconds`, `rustdrive_thumbnail_requests_total{result}` (`hit`, `pending`, `none`). No label names a tenant or a file.

### TH14. Surfaces

| Surface | Change |
| --- | --- |
| REST | `GET /v1/files/{id}/thumbnail`, `GET /v1/s/{token}/thumbnail`; `hasThumbnail` on files and on public nodes |
| Web grid | The picture replaces the icon once it has loaded; the list view keeps icons. Only tiles on screen ask, six at a time; a pending one asks again after 1, 2, 4 and 8 s, then keeps its icon |
| Web preview | The thumbnail shows at once while the original loads, and stays, with a note, when the original is over the size limit |
| Public link page | Like the grid, when the link has no cap |
| Accessibility | The picture is decorative (empty `alt`), because the file's name is next to it; screen readers hear nothing new. The tile keeps its size while loading, so nothing jumps. No status is announced per tile. No fade with reduced motion. In the preview pane the `alt` is the file name |
| TUI | The preview shows the thumbnail where it shows only metadata today (over 8 MiB, WebP, GIF), with the name as text; `--images off` still applies |
| S3, WebDAV, MCP, user CLI | None. Finder and Explorer read the originals themselves; a thumbnail in a listing would look like a file |

### TH15. Tenant moves
`thumbnails` is a tenant table with the `Copy` and `Rows` rules, after `blobs` (`pg/moves/manifest.rs:162`), keyed by `tenant_id` first for phase 9's row filter. Objects do not move: shards share the bucket. Pending jobs move with `jobs`. A request during the fence that would queue a job gets the usual `503 tenant_moving`.

### Ports and adapters

| Port | Adapter | Used by |
| --- | --- | --- |
| `ThumbnailRenderer` (bytes in, JPEG or reason out; its version) | `adapters/thumbnails-wasmtime`, fake | `thumbnail` job |
| `ThumbnailRepo` (find, record, drop by source, page for the purge) | `pg/thumbnails.rs`, fake | request, job, `drop_thumbnails`, purge |
| `BlobStore`, `BlobRepo`, `TenantRepo`, `JobQueue`, `EventRepo`, `Clock` (existing) | existing | all |

The object is encrypted in memory and written with one `put`. The staging step exists for content whose hash is unknown until its end; here it would be five requests for 30 KB.

## Risks / Trade-offs

Risk-register items touched: "WASM hook escape or resource abuse" (same engine, fewer powers), "Large files through API nodes" (size limit, worker only) and "Convergent encryption reveals 'same file'" (random keys, version-based tag).

| Risk | Mitigation |
| --- | --- |
| A decoder bug and a sandbox escape together reach the process that holds the keys | No imports, supported wasmtime line, advisory check in CI, the off switch, the port to move it to its own process |
| wasmtime needs frequent security updates, and more now depends on it | The long-term-support line; the check fails CI when one is missing |
| A thumbnail outlives shredded or deleted content | One function, the locked re-check at commit, a foreign key without cascade, race tests (3.4) |
| First view feels slow on a small server | Measured in 1.4 before anything is built on it; making them at upload is one more line |
| Crafted files keep the decoder busy | Limits, recorded failures, two slots |
| A readable thumbnail shows content on somebody's screen in a shared room | Same access as the file; the list view has none |
| `hayro` is young | Release 2 only, after the corpus check |

## Migration Plan

Shard migration 1500 creates one empty table, with no change to existing ones. An upgrade does nothing until somebody opens a folder. Mixed versions are safe for reading: an older worker never claims the new job kind, and thumbnails stay pending. An older worker's GC, however, would fail on a source that has a thumbnail, because of the foreign key, and retry on later passes until it is upgraded: nothing is lost. An older node's blob shred would leave the thumbnail's key alive, so turn the feature on only once every node is upgraded; the release note says to start with `thumbnails.enabled = false` on multi-node installations.
Rolling back: purge first, then go back.

## Questions for the owner

1. **Which files get pictures (TH1)?** Recommended: photos and images first; PDF first page next, after a check on real files; no video or Office.
2. **iPhone HEIC photos (TH2)?** Recommended: not now. The format is covered by patents; ask a lawyer first. They keep an icon.
3. **When are they made (TH6)?** Recommended: the first time somebody opens the folder. Nothing slows uploads and nothing is spent on files nobody views; the first look takes some seconds to fill in.
4. **Public links (TH10)?** Recommended: show them, except on links with a download limit; looking is not logged as a download.
5. **Confidential folders (TH7)?** Recommended: yes, with the same protection as the files.
6. **Do they use up people's quota (TH11)?** Recommended: no.
7. **On or off after an upgrade (TH12)?** Recommended: on, with a switch and a command that deletes them all.
