# Rustdrive

Rustdrive is a self-hosted, Google-Drive-class file backend in Rust. RustFS stores encrypted bytes, PostgreSQL holds the file tree and metadata, and Pyloros handles identity, RBAC and ReBAC. On top of one REST API sit a SvelteKit web app, a CLI, a terminal UI, S3 and WebDAV gateways, an MCP server for AI agents, webhooks and WebAssembly upload hooks, and publishing to IPFS, Arweave and static sites.

One binary runs every role (`rustdrive serve --role api,worker,...`). Nodes are stateless, tenants can be spread over several PostgreSQL shards and moved between them online, and every external system sits behind a port so it can be swapped or faked in tests.

![The drive browser](docs/images/web-drive.png)

## Contents

- [What it does](#what-it-does)
- [Status](#status)
- [Architecture](#architecture)
- [Screenshots](#screenshots)
- [Quick start](#quick-start)
- [Everyday commands (just)](#everyday-commands-just)
- [Repository layout](#repository-layout)
- [Documentation](#documentation)

## What it does

| Area | Features |
| --- | --- |
| Files and folders | Upload (simple and resumable tus, files of many GB), streamed downloads with ranges, folder tree, rename, move, copy, versions and restore, trash, retention policies for trash and versions |
| Sharing and access | Share with users, groups or the organization as viewer, commenter or editor; share links with expiry, password and download cap; file requests (upload-only links, virus-scanned in quarantine); shared-with-me |
| Security | OIDC login through Pyloros; product roles (RBAC) from token claims and per-file ReBAC in the Pyloros graph; fails closed (503) when authorization cannot answer; 404 for what the caller cannot read; encryption at rest with per-tenant keys in a KMS; key rotation and crypto-shredding; legal holds; hash-chained, signed audit log |
| Metadata and search | Namespaced JSON metadata with JSON Schemas, labels, comments with mentions, annotations, a filter-language search that respects authorization |
| Other ways in | `rustdrive` CLI and TUI, S3 API (rclone, aws-cli, backup tools), WebDAV (Finder, Explorer, davfs2), MCP server for AI agents |
| Automation | Change feed with resumable cursors and live SSE, signed webhooks, WebAssembly pre- and post-commit upload hooks in a sandbox |
| Publishing | IPFS pins, Arweave archives, audit checkpoints anchored on Arweave, a folder published as a static site |
| Operations | Horizontal scaling, singleton leader election, blob GC, OpenTelemetry traces, Prometheus metrics, Grafana dashboards and alerts, Helm chart, tenant-per-shard PostgreSQL with fenced and online tenant moves |

## Status

Every phase of [ROADMAP.md](ROADMAP.md) is implemented and tested in CI. What remains are verification tasks that need infrastructure CI does not have yet: the reference cluster (load and chaos targets of phases 7 to 9), the Pyloros image in CI (the role × endpoint authorization matrix against real Pyloros; it runs against a fake in CI and passes against the real image locally) and manual desktop-client checks of WebDAV.

| Phase | Scope | State |
| --- | --- | --- |
| 0 · Foundations | Workspace, CI, compose stack, role-based binary, blob store port | Done |
| 1 · Core drive | Tenancy, auth, tree, tus uploads, versions, trash, encryption, change feed, audit log, web drive browser | Done |
| 2 · Sharing and authz | ReBAC adapter, permissions, share links, file requests with ClamAV, web sharing | Built; CI Pyloros checks pending |
| 3 · Metadata and search | Metadata and schemas, annotations, comments, labels, search | Built; CI Pyloros check pending |
| 4a · S3 and WebDAV | Access keys, app passwords, S3 API, WebDAV | Done |
| 4b · MCP and CLI | MCP server, CLI with device-flow login and sync | Done |
| 4c · TUI | Terminal UI on Termite; an operations console since `tui-console` | Done |
| 5 · Events and hooks | SSE, signed webhooks, WASM hooks, SSRF-safe egress | Done |
| 6 · Decentralized publishing | IPFS, Arweave, anchored checkpoints, static sites | Done |
| 7 · Scale and ops | Multi-node, leader election, GC, telemetry, load tests, Helm | Built; reference-cluster run pending |
| 8 · Tenant sharding | Catalog, tenant-per-shard routing and gate, fenced tenant moves | Built; reference-cluster run pending |
| 9 · Online tenant move | Logical replication with a seconds-long fence, chaos-tested on kind | Built; reference-cluster run pending |

## Architecture

### System

Every interface calls the same application core, which is the only path to storage, keys and Pyloros. Workers run the same use cases in the background and are the only role that talks to IPFS and Arweave.

```mermaid
flowchart LR
  WEB["Web app"] --> API["api: REST and SSE"]
  CLI["CLI and TUI"] --> API
  S3C["S3 clients"] --> S3["s3"]
  DAVC["WebDAV clients"] --> DAV["dav"]
  AGENT["MCP agents"] --> MCP["mcp"]
  VISITOR["Site visitors"] --> SITES["sites"]
  API --> CORE["Application core"]
  S3 --> CORE
  DAV --> CORE
  MCP --> CORE
  WORKER["worker"] --> CORE
  CORE --> HOOKS["hooks: WASM sandbox"]
  CORE --> PG[("PostgreSQL catalog and shards")]
  CORE --> RUSTFS[("RustFS")]
  CORE --> PYL["Pyloros: OIDC, RBAC, ReBAC"]
  CORE --> KMS["KMS: Vault transit"]
  WORKER --> IPFS["IPFS Kubo and Cluster"]
  WORKER --> AR["Arweave"]
  SITES --> RUSTFS

  style CORE fill:#E3F2FD,stroke:#1565C0
  style PG fill:#FFF3E0,stroke:#E65100
  style RUSTFS fill:#FFF3E0,stroke:#E65100
  style PYL fill:#F3E5F5,stroke:#6A1B9A
```

| Role | Serves |
| --- | --- |
| `api` | REST API, SSE change feed, tus uploads, OpenAPI document |
| `worker` | Job queue and singletons: virus scan, webhooks, purge, GC, audit writer, IPFS, Arweave, tenant moves |
| `s3`, `dav`, `mcp` | The S3 API, WebDAV and the MCP server, each a protocol layer over the same use cases |
| `sites` | Published static sites on their own domain, without app cookies |
| `hooks` | The WebAssembly hook runtime, a separate process with fuel, memory and time limits |

### Backend: hexagonal layers

Dependencies point inward. `domain` has no I/O; `application` holds the use cases and one port per external concern; adapters implement the ports and interfaces drive the use cases. `scripts/check_dependency_direction.py` enforces it in CI.

```mermaid
flowchart TB
  HTTP["interfaces: http, s3, webdav, mcp, sites"] --> APP["application: use cases"]
  BIN["bin/rustdrive: wiring, roles, admin"] --> HTTP
  BIN --> ADAPT["adapters"]
  APP --> PORTS["ports: one trait per concern"]
  APP --> DOMAIN["domain: entities, policies, no I/O"]
  ADAPT --> PORTS
  ADAPT --> PGA["postgres: repos, queue, outbox, audit"]
  ADAPT --> RFA["rustfs: S3 blob store"]
  ADAPT --> PYA["auth-pyloros: tokens, ReBAC"]
  ADAPT --> KMSA["kms, clamav, ipfs, arweave, egress, hooks"]
  FAKES["fakes: in-memory ports for tests"] --> PORTS

  style DOMAIN fill:#C8E6C9,stroke:#2E7D32
  style APP fill:#E3F2FD,stroke:#1565C0
  style PORTS fill:#E3F2FD,stroke:#1565C0
```

A read of shared content, end to end:

```mermaid
sequenceDiagram
  participant C as Client
  participant A as api role
  participant U as Use case
  participant Z as Authz port
  participant P as Pyloros ReBAC
  participant D as PostgreSQL shard
  participant B as RustFS
  C->>A: GET /v1/files/id/content with bearer token
  A->>A: verify token, map roles, pick tenant
  A->>U: download
  U->>Z: can caller read node
  Z->>P: check, through a short-TTL decision cache
  P-->>Z: allowed
  U->>D: current version and wrapped key
  U->>B: stream encrypted segments
  U-->>C: decrypted stream, ranges supported
```

Undetermined authorization answers are 503, never a denial or an allow; a node the caller cannot read is 404, one it can read but not change is 403.

### Tenants and shards

A catalog database maps each tenant to one PostgreSQL shard. Every shard refuses tenants it does not own (a database-enforced gate), and a tenant moves between shards either fenced (copy under a short write stop) or online (logical replication with a fence of seconds).

```mermaid
flowchart LR
  NODE["rustdrive node"] --> ROUTER["Tenant router"]
  ROUTER --> CAT[("catalog: placements, epochs")]
  ROUTER --> S0[("shard s0")]
  ROUTER --> S1[("shard s1")]
  S0 -->|"online move: publication"| S1
  MOVER["worker: tenant mover"] --> CAT
  MOVER --> S0
  MOVER --> S1
```

### Frontend: MVVM

The web app in `web/` is a SvelteKit 2 / Svelte 5 single-page app. Views only render and bind; view models hold the screen logic and are tested without a browser; models wrap the API client generated from the OpenAPI document.

```mermaid
flowchart LR
  ROUTE["routes: thin pages"] --> VIEW["views: .svelte components"]
  ROUTE --> VM["viewmodels: runes, one per screen"]
  VIEW -->|"bindings and events"| VM
  DI["di.ts: wiring"] --> VM
  VM --> MODEL["models: services and types"]
  MODEL --> CLIENT["generated OpenAPI client"]
  MODEL --> TUS["tus uploads"]
  MODEL --> SSE["SSE change feed"]
  CLIENT --> REST["Rustdrive REST API"]
  TUS --> REST
  SSE --> REST
  MODEL --> OIDC["Pyloros: OIDC with PKCE"]

  style VM fill:#E3F2FD,stroke:#1565C0
  style MODEL fill:#C8E6C9,stroke:#2E7D32
```

| Layer | Holds | Tested with |
| --- | --- | --- |
| Model | API client, AuthService, UploadService, ChangeFeed | Vitest |
| ViewModel | Screen state, commands (upload, move, share), loading and errors | Vitest with fake services |
| View | Markup bound to one view model; no fetch, no rules | Testing Library, Playwright |

The access token lives in memory only, the app is served under a strict CSP, and published sites are served from a separate domain.

## Screenshots

The web app follows the system's light or dark theme:

| | |
| --- | --- |
| ![Drive browser, light theme](docs/images/web-drive.png) | ![Drive browser, dark theme](docs/images/web-drive-dark.png) |
| Drive browser with labels (light) | The same drive in the dark theme |
| ![Sharing](docs/images/web-share.png) | ![Row actions](docs/images/web-menu.png) |
| Sharing with people and links | Row actions in the More actions menu |
| ![File preview](docs/images/web-details.png) | ![Versions](docs/images/web-versions.png) |
| Preview with comments and metadata | Version history |
| ![Search](docs/images/web-search.png) | ![Trash](docs/images/web-trash.png) |
| Search with the filter language | Trash |
| ![Webhooks](docs/images/web-admin.png) | ![Published sites](docs/images/web-sites.png) |
| Webhooks administration | Published sites |
| ![Storage usage and warning](docs/images/web-usage.png) | ![Admin usage](docs/images/web-admin-usage.png) |
| Storage usage in the sidebar, with the warning banner from 80 % | Admin → Usage: plan, last 30 days, users and their caps |
| ![Admin retention](docs/images/web-admin-retention.png) | |
| Admin → Retention: policies, a change waiting for its time, legal holds | |

<img src="docs/images/web-mobile.png" alt="Navigation drawer on a phone" width="260">

The `rustdrive` CLI renders tables, panels and a progress bar with [Termite](https://github.com/vanedaltro/termite) on a terminal, and plain text for pipes, `--json` and `NO_COLOR` (`docs/cli.md`):

![A CLI session](docs/images/cli-demo.gif)

![Files from the CLI](docs/images/cli-files.png)

![Sharing, links and whoami from the CLI](docs/images/cli-sharing.png)

![Storage usage from the CLI](docs/images/cli-usage.png)

The operator commands of the same binary print plain text:

![Admin commands](docs/images/cli-admin.png)

`rustdrive tui` is a console on the same binary: Home, Files, Activity, the tenant's Admin screens and, for the install's operators, a read-only Operator view of shards, tenants and moves (`docs/tui.md`). These frames come from `rustdrive tui --demo`:

| | |
| --- | --- |
| ![TUI Home, dark theme](docs/images/tui-home-dark.png) | ![TUI Home, light theme](docs/images/tui-home-light.png) |
| Home: transfers, storage, jobs, keys, the install and alerts (dark) | The same Home in the light theme |
| ![TUI Admin Jobs](docs/images/tui-admin-jobs.png) | ![TUI Operator Moves](docs/images/tui-operator-moves.png) |
| Admin → Jobs with states and last errors | Operator → Moves with each move's step track |

![TUI Admin Usage: the plan, the users and their caps](docs/images/tui-admin-usage.png)

![TUI Admin Retention: a folder's policy with a change that waits for its time](docs/images/tui-admin-retention.png)

The preview of a WebP file shows the server's thumbnail in half-block cells, marked as reduced; the original is not downloaded (a frame of `crates/tui/tests/replay_preview.rs`):

![TUI preview of a WebP file: its reduced picture in half-block cells, then its metadata](docs/images/tui-preview-thumbnail.png)

![TUI Home, high-contrast theme](docs/images/tui-high-contrast.png)

## Quick start

Requirements: Rust (pinned in `rust-toolchain.toml`; rustup installs it), Docker with Compose v2.20+, Node.js 22 for the web app (`web/.nvmrc`), Python 3 for `scripts/`, and [just](https://github.com/casey/just) (`brew install just` or `cargo install just`).

```sh
just stack-up          # PostgreSQL, 4-node RustFS, Pyloros, Vault, Kubo, ClamAV
just migrate           # apply the migrations
just serve api,worker  # run a node on :8080
just ready             # 200 once every dependency answers
```

For the full local environment the browser tests use (the web app on `http://127.0.0.1:28080`, sites on `*.sites.localhost:8091`), seed Pyloros once and start the nodes:

```sh
PATH=<cyberauth dir>:$PATH deploy/pyloros/seed-dev.sh   # see deploy/README.md
just stack-serve       # web app, api+worker+s3, hooks and sites, in the background
just web-stack         # the Playwright suite against them
just stack-stop
```

Configuration comes from a file or `RUSTDRIVE_<SECTION>__<KEY>` environment variables; see [docs/operations.md](docs/operations.md#configuration). [deploy/README.md](deploy/README.md) covers the stack's services, ports and logins.

## Everyday commands (just)

`just` lists every recipe. The ones you will use most:

| Task | Command |
| --- | --- |
| Build the workspace / a release binary with the TUI | `just build` / `just release` |
| Format, then all static checks (fmt, clippy, dependency direction, complexity, image pins, OpenSpec) | `just fmt` then `just check` |
| Workspace tests (database tests use the dev stack's PostgreSQL) | `just test` |
| One package or test target | `just test-pkg rustdrive-postgres tree` |
| A single test by name | `just test a_fence_gets_the_gate` |
| Authorization suites over the in-memory ReBAC graph | `just test-rebac` |
| Web app: type check, lint, unit tests, build | `just web-test` |
| Web app dev server with hot reload | `just web-dev` |
| Playwright against fakes / against the real stack | `just web-e2e` / `just web-stack` |
| Everything a pull request must pass | `just gate` |
| Regenerate the OpenAPI document and web API types | `just openapi` |
| Run the CLI or the TUI from source | `just cli ls -l drive:/` / `just tui` |
| Online-move tests on a native logical-replication pair | `just pair-up`, `just test-online`, `just pair-down` |
| Dev stack status, logs, stop, reset | `just stack-ps`, `just stack-logs pyloros`, `just stack-down`, `just stack-reset` |

Debugging:

| Need | How |
| --- | --- |
| Verbose server logs | `RUST_LOG=rustdrive=debug,info just serve api,worker` |
| A test's output and backtrace | `RUST_BACKTRACE=1 cargo test -p rustdrive-http --test content -- --nocapture` |
| Readiness and what it waits for | `just ready`, then the node's log (each failing dependency is named) |
| Metrics of a running node | `just metrics shard_ready` |
| A dependency's logs | `just stack-logs postgres` (or `pyloros`, `rustfs1`, ...) |
| Logs of the stack-serve nodes | `.stack-state/rustdrive.log`, `rustdrive-hooks.log`, `rustdrive-sites.log` |

Tests that need a service skip themselves when it is not configured: `RUSTDRIVE_TEST_DATABASE_URL` (set by the justfile to the dev stack's PostgreSQL), `RUSTDRIVE_CONFORMANCE_ENDPOINT` for the blob-store suite ([docs/blob-store.md](docs/blob-store.md)), the Vault and Pyloros variables in [docs/ci.md](docs/ci.md). Functions stay within cognitive complexity 15 in Rust (clippy) and 12 in the web app (eslint).

## Repository layout

```text
crates/
  domain/              entities, value objects, policies; no I/O
  application/         use cases, ports (one per concern) and their in-memory fakes
  crypto/              segmented AEAD format, key wrapping
  api-types/           types shared by the API, the client and the OpenAPI document
  adapters/            postgres, rustfs, auth-pyloros, kms, clamav, egress, ipfs-kubo, arweave,
                       hooks-wasmtime, hooks-client, hooks-protocol
  interfaces/          http (REST, SSE, OpenAPI), s3, webdav, mcp, sites
  client/              API client shared by the CLI, TUI and tests
  cli/                 the `rustdrive` client commands
  tui/                 the Termite terminal UI
  bin/rustdrive/       the binary: serve, migrate, admin, client commands, wiring
  blob-conformance/    BlobStore conformance suite and in-memory store
web/                   SvelteKit web app (MVVM)
migrations/            shard migrations; migrations-catalog/ for the catalog
deploy/                compose stack, Helm chart, kind manifests, dashboards, alerts, Pyloros setup
loadtest/              k6 load tests and chaos scenarios
examples/hooks/        WebAssembly upload hooks
scripts/               repository checks, smoke tests, kind and replication helpers
docs/                  architecture, operations, API and operator guides
openspec/              specs and change proposals (OpenSpec)
```

## Documentation

| Topic | Documents |
| --- | --- |
| Design | [Architecture and decision log](docs/architecture.md), [roadmap](ROADMAP.md), [OpenSpec specs and changes](openspec/) |
| API | [Conventions](docs/api/conventions.md), [files](docs/api/files.md), [downloads](docs/api/downloads.md), [sharing](docs/api/sharing.md), [share links](docs/api/share-links.md), [file requests](docs/api/file-requests.md), [change feed](docs/api/changes.md), [webhooks](docs/api/webhooks.md), [storage usage](docs/api/usage.md), [retention](docs/api/retention.md), [metadata](docs/api/metadata.md), [schemas](docs/api/metadata-schemas.md), [labels](docs/api/labels.md), [comments](docs/api/comments.md), [annotations](docs/api/annotations.md), [search](docs/api/search.md) |
| Clients | [CLI](docs/cli.md), [TUI](docs/tui.md), [S3](docs/s3.md), [WebDAV](docs/webdav.md), [access keys and app passwords](docs/access-keys.md), [MCP](docs/mcp.md), [web app](web/README.md) |
| Security | [Authentication](docs/authentication.md), [authorization](docs/authz.md), [Pyloros setup](docs/pyloros.md), [encryption](docs/encryption.md), [key rotation and shredding](docs/keys.md), [audit log](docs/audit.md), [egress and SSRF](docs/security/egress.md), [privacy](docs/privacy.md) |
| Extensions | [Upload hooks](docs/hooks.md), [hook admin](docs/admin/hooks.md), [thumbnails](docs/thumbnails.md), [AI insights](docs/ai.md), [published sites](docs/sites.md), [IPFS](docs/storage/ipfs.md), [Arweave](docs/storage/arweave.md), [blob store](docs/blob-store.md) |
| Operations | [Operating Rustdrive](docs/operations.md), [storage quotas and usage](docs/quotas.md), [operator guides](docs/ops/README.md), [Coolify](docs/ops/coolify.md), [Helm](docs/ops/helm.md), [scaling](docs/ops/scaling.md), [observability](docs/ops/observability.md), [GC](docs/ops/gc.md), [chaos tests](docs/ops/chaos.md), [upgrades](docs/ops/upgrades.md), [sharding](docs/ops/sharding/README.md), [tenant moves](docs/ops/sharding/moves.md), [online moves](docs/ops/sharding/online-moves.md) |
| Development | [CI and nightly workflows](docs/ci.md), [development stack](deploy/README.md), [justfile](justfile) |
