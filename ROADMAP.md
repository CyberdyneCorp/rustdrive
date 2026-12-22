# Rustdrive Roadmap

Phases 0–9, about 27–31 weeks run back to back. Encryption, the change feed and the audit log land in phase 1 because adding them later would be costly. Every phase is one or more OpenSpec changes under `openspec/changes/`. A phase is done when its exit gate passes in CI. Then its changes are archived into `openspec/specs/`.

Architecture reference: [docs/architecture.md](docs/architecture.md). Source plan: [Rustdrive — Architecture & Delivery Plan](https://claude.ai/artifact/TLkPZ5dYiro8iNtHfM2guV).

```mermaid
flowchart TD
  P0["0 · Foundations<br/>1–2 wk"] --> P1["1 · Core drive<br/>4–5 wk"]
  P1 --> P2["2 · Sharing & authz<br/>3 wk"]
  P2 --> P3["3 · Metadata & search<br/>2 wk"]
  P3 --> P4a["4a · S3 + WebDAV"]
  P3 --> P4b["4b · MCP + CLI"]
  P3 --> P4c["4c · TUI"]
  P4a --> P5["5 · Events & hooks<br/>3 wk"]
  P4b --> P5
  P4c -.-> P5
  P5 --> P6["6 · Decentralized & publishing<br/>3 wk"]
  P6 --> P7["7 · Scale & ops<br/>2 wk"]
  P7 --> P8["8 · Tenant sharding<br/>3 wk"]
  P8 --> P9["9 · Online tenant move<br/>2–3 wk"]
  W["Web app (SvelteKit) — parallel workstream, ships each phase's screens"] -.-> P1 & P2 & P3 & P4a & P5 & P6
```

Phase 4 (4–5 weeks) runs as three parallel changes. Phase 5 does not depend on 4c, the TUI. The web app is not a separate phase: each phase change includes its web screens, and its exit gate covers those flows in Playwright.

## Phases and exit gates

| Phase | OpenSpec change | Length | Scope | Exit gate |
| --- | --- | --- | --- | --- |
| 0 · Foundations (done) | `phase-0-foundations` | 1–2 wk | Cargo workspace, CI, compose stack, role-based binary, BlobStore port, Pyloros setup script | Stack up and health green; BlobStore conformance passes on RustFS and MinIO |
| 1 · Core drive (done) | `phase-1-core-drive` | 4–5 wk | Tenancy, token auth, tree, tus uploads, downloads, versions, trash, encryption, change feed, job queue, audit log; web shell + drive browser | 5 GB resumable upload survives a node restart; audit tamper test and crypto-shred test pass |
| 2 · Sharing & authz (done) | `phase-2-sharing-authz` | 3 wk | ReBAC adapter, permissions, shared-with-me, share links, file requests + ClamAV; web sharing | Role × endpoint authz matrix passes; Pyloros contract tests pass |
| 3 · Metadata & search (done) | `phase-3-metadata-search` | 2 wk | Namespaced metadata + schemas, annotations, comments, labels, search; web preview + metadata editor | Metadata survives new versions; search results respect authz |
| 4a · S3 + WebDAV (done) | `phase-4a-s3-webdav` | 4–5 wk (parallel) | Access keys, app passwords, S3 API, WebDAV; web settings | ceph/s3-tests subset and litmus pass |
| 4b · MCP + CLI (done) | `phase-4b-mcp-cli` | (parallel) | MCP server, clap CLI with device flow and sync | MCP tool tests pass; CLI end-to-end suite passes against compose |
| 4c · TUI (done) | `phase-4c-tui` | (parallel) | Termite TUI screens | Termite pinned (tag `v0.2.0`) with its `MIT OR Apache-2.0` license recorded; replay snapshot tests pass |
| 5 · Events & hooks (done) | `phase-5-events-hooks` | 3 wk | SSE watch, signed webhooks, WASM pre/post-commit hooks; web automation admin | A hook can block a commit; SSRF test suite passes |
| 6 · Decentralized (done) | `phase-6-decentralized-publishing` | 3 wk | IPFS pins, Arweave uploads, anchored audit checkpoints, publish folder as website; web publishing | CIDs match Kubo; Arweave tested via arlocal in CI |
| 7 · Scale & ops | `phase-7-scale-ops` | 2 wk | Multi-node, leader election, blob GC, telemetry, load tests, Helm chart | Load targets met on 3 API + 2 worker nodes; chaos test passes |
| 8 · Tenant sharding | `phase-8-tenant-sharding` | 3 wk (after phase 7) | Tenant-per-shard PostgreSQL with a catalog database (not Citus), routing and a database-enforced tenant gate, per-shard workers, events and replicas, onboarding placement, fenced tenant move with verification, shard operations, two-shard Helm and kind topology; the online move is recommended for phase 9 | Isolation sweep and routing probe pass on two shards; a shard outage affects only its tenants; a tenant moves under load with no lost writes, cursor continuity and `audit verify` passing |
| 9 · Online tenant move | `phase-9-online-tenant-move` | 2–3 wk (after phase 8) | Online tenant move with PostgreSQL logical replication: a per-move publication with a tenant row filter (no `TRUNCATE`) and a subscription copy and stream the tenant while it writes; a short, capped fence reusing phase 8's gate, drain and cut-over; verification before, under and after the fence on phase 8's checksums; DDL lockout during moves; replication prerequisites probe with fallback to the fenced move; least-privilege replication role over verified TLS; no orphaned slots or publications; lag and WAL-retention metrics; drop of the legacy shard tables | Online moves under load with fence p99 < 2 s (max 5 s), no lost writes, exactly-once webhooks, cursor continuity and `audit verify` passing; chaos (subscriber killed, slot over its limit, mover killed) leaves no replication object; no other tenant's row reaches the destination |

Product changes after phase 9 extend earlier phases without a new phase row: `visual-refresh` (the CLI and web look) and `tui-console`, which turns phase 4c's TUI into an operations console (Home, Files, Activity, Admin and Operator sections, every `/v1/admin/*` area) and adds the read-only operator API `/v1/operator/*` over phase 8 and 9 data, off by default and behind the install permission `drive.operator.read` ([docs/tui.md](docs/tui.md), [docs/ops/operator-api.md](docs/ops/operator-api.md)). `quotas-usage-metering` adds storage quotas per tenant (from the organization's Pyloros plan) and per user, enforced on every interface, with usage counters, warnings, daily snapshots and their screens in the web app, the CLI and the TUI ([docs/quotas.md](docs/quotas.md)). The first release of `retention-legal-hold-worm` adds retention policies for trash and versions by tenant, drive and folder, and legal holds that no interface, administrator or background job deletes past ([docs/retention.md](docs/retention.md)). The first release of `thumbnails-previews` adds thumbnails of JPEG, PNG, WebP and GIF files, decoded in a WebAssembly sandbox in the worker and made the first time somebody looks, in the web grid, the preview, public link pages and the TUI ([docs/thumbnails.md](docs/thumbnails.md)).

A phase marked done is archived under `openspec/changes/archive/`. Verification tasks of an archived phase that need something CI or the repository does not have yet (the `PYLOROS_READ_TOKEN` secret, a person with desktop WebDAV clients, a nightly fuzz job) are tracked, word for word, in `openspec/changes/verification-backlog`.

## Capability map

Each capability is introduced by exactly one change. Later phases add new capabilities instead of editing ones that are not yet archived.

| Change | Capabilities (`openspec/specs/<name>`) |
| --- | --- |
| `phase-0-foundations` | `service-runtime`, `blob-store`, `dev-environment` |
| `phase-1-core-drive` | `tenancy`, `authentication`, `api-conventions`, `file-tree`, `file-upload`, `file-download`, `file-versions`, `blob-encryption`, `change-feed`, `background-jobs`, `audit-log`, `web-app-shell`, `web-drive-browser` |
| `phase-2-sharing-authz` | `access-control`, `sharing`, `share-links`, `file-requests`, `web-sharing` |
| `phase-3-metadata-search` | `file-metadata`, `annotations`, `comments`, `labels`, `search`, `web-metadata` |
| `phase-4a-s3-webdav` | `access-keys`, `s3-api`, `webdav-api`, `web-access-keys` |
| `phase-4b-mcp-cli` | `mcp-server`, `cli` |
| `phase-4c-tui` | `tui` |
| `phase-5-events-hooks` | `event-streaming`, `webhooks`, `upload-hooks`, `web-automation` |
| `phase-6-decentralized-publishing` | `ipfs-storage`, `arweave-storage`, `audit-anchoring`, `site-publishing`, `web-publishing` |
| `phase-7-scale-ops` | `horizontal-scale`, `blob-gc`, `observability`, `kubernetes-deployment` |
| `phase-8-tenant-sharding` | `tenant-sharding`, `tenant-move`, `shard-operations` |
| `phase-9-online-tenant-move` | `online-tenant-move`, `shard-replication` |
| `quotas-usage-metering` | `quotas`, `usage-metering`, `web-usage` |
| `retention-legal-hold-worm` (first release) | `retention`, `legal-hold`, `web-retention` |
| `thumbnails-previews` (first release) | `thumbnails`, `web-thumbnails` |
| `ai-metadata-pipeline` (first release) | `ai-consent`, `ai-insights`, `web-ai-insights` |

## Risk commitments by phase

| Phase | Committed mitigations |
| --- | --- |
| 0–1 | RustFS only through its S3 API; conformance in CI against RustFS and MinIO; pinned images |
| 1 | Encryption on by default; per-tenant convergent dedup with HMAC'd object keys; random DEKs for confidential folders; crypto-shredding; backpressured streaming with segment-aligned Range; single elected audit writer + tamper test; browser token in memory only, strict CSP |
| 2 | Pyloros contract tests against a pinned image; `check/bulk` per page, short-TTL decision cache with cross-node invalidation within 2 s, local `share_index`, perf budget test; file-request rate limits, caps, virus scan, expiry |
| 4 | Termite pinned to a git tag and commit with its license recorded; Termite kept out of the server crates and the client crate (the CLI styles its output with it since visual-refresh, which reversed "CLI free of Termite"); WebDAV over TLS only with scoped, revocable app passwords |
| 5 | Hook worker isolation (separate process, fuel, epoch deadline, memory limit, no WASI FS, egress allowlist); webhook SSRF protection and authz re-check at delivery |
| 6 | Plaintext only via confirmed publish with `site.publish`; anchor-only Arweave mode; crypto-shredding documented for permanent copies |
| 7 | Per-node throughput metrics and horizontal scaling; audit chain leader election verified under multi-node load |
| 8 | No cross-tenant access through routing: every shard refuses tenants it does not own (database-enforced gate), shard identity checked at connect, isolation sweep plus a per-shard routing probe on two shards; object-key prefixes unique across shards; blob objects deleted only by the shard where the tenant is active; moved audit chains verified before cut-over and the move itself audited; shard connection strings only from secret files |
| 9 | Only the moving tenant's rows are replicated (row filter per table, no `TRUNCATE`, publication checked against the manifest, isolation test); the destination refuses the tenant until cut-over (phase-8 gate); a fence capped at 5 s with unfence and retry; verification before and under the fence and a full check after cut-over that holds the source rows on a mismatch; no migration during an online move; WAL retention bounded and replication objects never orphaned; replication role limited to replicating published tables, over TLS `verify-full`, credentials only from secret files on mover nodes |

## Decisions taken

All design questions raised while writing the changes are closed; see the decision log in [docs/architecture.md](docs/architecture.md#decision-log). The two Pyloros questions were answered from its source (commit 7b0b5ff): tokens carry organization and role claims, and the drive → folder bridge works when `drive` declares all four permissions. Pyloros' 16-hop check limit adds a 14-level folder nesting cap from phase 1.

## Follow-up actions

- [x] Ask the Termite maintainer to add a license: done, Termite is `MIT OR Apache-2.0` with tagged releases (2026-12-05)
- [ ] Choose and register the sites domain name, with wildcard DNS and a wildcard certificate: blocks the first production deployment of the `sites` role, not phase 6 (docs and samples use the placeholder `rustdrive-sites.example`, development and CI `sites.localhost`)
- [ ] Ask the Pyloros maintainers to make the ReBAC check depth limit (`MAX_DEPTH = 16`) configurable, so the 14-level nesting cap can be raised
- [x] Keep `RebacAuthz`'s bulk checks off the Pyloros timeout: done in `bound-bulk-check-latency` with bulk checks of 25 items, 4 at a time, and a search that checks the page's candidates first. The cost was not the round trip per chunk: Pyloros evaluates a bulk check's items one after another, so one 100-item request took 0.2 s to over 1 s on a CI runner
- [ ] Ask the Pyloros maintainers to evaluate a `check/bulk`'s items together instead of one after another (about 19 statements per item for a drive owner), and to keep its edge lookup from staying on a sequential scan planned while the relationship table was nearly empty ([design](openspec/changes/archive/2026-12-16-bound-bulk-check-latency/design.md))
- [ ] Ask the Pyloros maintainers to let a service client read the admin entitlement listing (a read scope such as `entitlements:read`, filtered by organization), so `quotas.plan_source = "pyloros"` can replace operator-recorded plans ([pyloros](docs/pyloros.md#the-entitlement-directory))
- [ ] Ask the Pyloros maintainers for outbound `entitlement.*` webhooks, so a grant or revocation syncs the tenant's plan at once instead of at the next sync interval
- [ ] Repeat the thumbnail load check (thumbnails task 6.2) on a real 2-CPU amd64 host: on the laptop, an uncounted trial at load average 200 to 350 let a worker claim about one job a second across all kinds, so virus scans and webhook deliveries waited up to a minute behind a folder of photos ([run](docs/ops/reference-runs/thumbnails-load-2026-12-19-6ac14278/results.md))

## Backlog (not scheduled)

- WORM storage (RustFS object lock) and minimum retention: the second release of `retention-legal-hold-worm`, not decided. A spike against the pinned RustFS and MinIO comes first (task group 7), then the owner's go or no-go. Retention policies and legal holds are done
- PDF thumbnails (first page): the second release of [`thumbnails-previews`](openspec/changes/thumbnails-previews/design.md), after its renderer is run over at least 500 real PDFs (task group 7) and the owner's go or no-go. Thumbnails of JPEG, PNG, WebP and GIF are done
- AI metadata pipeline via the AminiLLM gateway: OCR, summaries, auto-tags, pgvector semantic search: accepted in [`ai-metadata-pipeline`](openspec/changes/ai-metadata-pipeline/design.md), release 1 (a Describe button for texts and pictures) is built, off by default, and waits for its load check, a quality run on the real gateway and the owner's go or no-go
- Storage tiers and lifecycle rules (RustFS → IPFS/Filecoin/Arweave by folder policy)
- C2PA provenance reading
- Delta sync client with FastCDC chunking
- Server-blind end-to-end encrypted folders; key capsules for sharing encrypted IPFS/Arweave copies
- Data-subject export and erasure integrated with Pyloros erasure webhooks
- Web admin console via Termite's browser transport
- CyberdyneAuth adapter behind `AuthPort` / `AuthzPort`
- NATS JetStream event bus
