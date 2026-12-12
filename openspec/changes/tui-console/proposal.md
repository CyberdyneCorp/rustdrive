# Proposal

A product change after phase 9, like `visual-refresh`; it extends phase 4c's TUI ([ROADMAP.md](../../../ROADMAP.md), row `4c · TUI`) and adds a read-only operator API over phase 8 and 9 data (rows `8 · Tenant sharding` and `9 · Online tenant move`). Decisions K1–K22 are in [design.md](design.md).

## Why

`rustdrive tui` today is a file client with one admin action: a two-pane browser, a transfer queue, preview, sharing forms, search, the palette, a polled activity feed, and audit verify from the palette (`openspec/specs/tui/spec.md`). The owner wants the terminal client to be "really cool": a console with a home dashboard, every tenant-admin feature the REST API offers, and an install-wide operator view. Termite already provides the widgets (tabs, tables, charts, sparklines, gauges, motion, Markdown, inline images, editors, choices, calendar, OSC 8 links, themes, toasts; see design K2).

Two gaps stop this:

- **Operator data has no API.** Shards, placements, moves and cross-shard reports exist only in `rustdrive admin shard|tenant|catalog|report` (`crates/bin/rustdrive/src/admin/`). Those commands open the catalog and shard databases directly. A TUI that stays an API client, and works remotely, cannot show them.
- **The TUI is behind the `tui` cargo feature.** The feature exists to keep Termite out of default builds (phase 4c decision C11). Since `visual-refresh` (V5), `rustdrive-cli` depends on Termite, so every `rustdrive` build already links it. The feature now only hides the subcommand.

## What Changes

- **New console navigation.** Five top-level sections: Home, Files, Activity, Admin and Operator. They are tabs with a collapsible sidebar. The command palette, a help overlay (`?`) and mouse support work everywhere. The current browser, queue, preview, share, search and audit screens move under Files, Activity and Admin. Their behaviour does not change.
- **Home dashboard.** Recent files, the client's own transfer throughput chart, an activity sparkline from the change feed, a jobs-health tile, key and audit status, and alerts. It shows install usage gauges only for operators.
- **Admin section (tenant).** One screen per `/v1/admin/*` area plus the tenant's automation:
  - jobs, with live refresh, filters and requeue;
  - keys: status, rotate, and shred with typed confirmation;
  - groups and their members;
  - audit: log browser, verify, anchoring;
  - egress allowlist, webhooks and deliveries, hooks and bindings, Arweave credits, IPFS remote pinning, bucket aliases, access keys, sites.
- **Operator section.** Shard grid with readiness, tenants table with placement and size, moves timeline with phase progress, usage across shards, job backlog across shards, and node gauges. It is backed by **new read-only endpoints under `/v1/operator/`**.
- **Operator authorization.**
  - A new install-wide permission, `drive.operator.read`.
  - It counts only when Pyloros grants it as an explicit permission in one configured operator organization (`operator.org_id`). It is never implied by a role.
  - It needs the `rustdrive:admin` scope.
  - It is off by default (`operator.enabled = false`; the routes answer 404 when off).
  - It fails closed (503 when the server cannot decide).
  - Responses never carry tenant content: no file names, paths, labels, metadata values, routing keys or secrets. Only IDs, counts, sizes, states and timings.
- **Live updates.** The activity feed and dashboard read the SSE stream `GET /v1/changes/watch`. If the stream is unavailable they fall back to the existing polling. Admin and operator screens poll only while visible, with backoff and `Retry-After`.
- **Polish.**
  - Dark, light and high-contrast themes, picked from the terminal's hint or a setting.
  - Animated transitions that a reduced-motion setting turns off.
  - Inline image previews (Kitty, iTerm2 or Sixel, with a cell fallback).
  - OSC 8 links, toasts, and an empty, loading and error state on every screen.
- **Admin scope at sign-in.** `rustdrive login --admin` and the TUI's sign-in page can ask for `rustdrive:admin`, which the admin and operator endpoints need. Today's default scope leaves it out (`DEFAULT_SCOPE` in `crates/client/src/auth/session.rs`).
- **BREAKING (build):** the `tui` cargo feature of `rustdrive` is removed. `rustdrive tui` is in every build, container images included. CI changes:
  - `tui.yml` drops its default-versus-`tui` build matrix and its `termite-free` job;
  - `cli.yml`'s `termite-free` job still keeps Termite out of the server crates and `rustdrive-client`.

## Capabilities

### New Capabilities
- `tui-console`: the console's navigation, dashboard, admin and operator screens, refresh, permissions in the UI, themes, motion and images.
- `operator-api`: the install-wide, read-only `/v1/operator/*` endpoints and their authorization.

### Modified Capabilities
- `tui`:
  - the requirement "Feature flag and Termite pinning" is replaced by "Termite pinning and the TUI in every build";
  - the launch opens Home;
  - the activity feed streams instead of polling;
  - the preview shows images inline.
- `cli`: `rustdrive login --admin` asks for the `rustdrive:admin` scope.

## Impact

- **Domain and application** (`crates/domain`, `crates/application`):
  - a new `InstallPermission` type, kept apart from `Permission`, so `Role::Admin => Permission::ALL` never grants it;
  - the authenticator computes the operator grant;
  - new ports `OperatorCatalog` and `ShardReports`, and operator use cases;
  - the CLI's `admin shard list` and `tenant list|show` move onto those use cases, with unchanged output (`report *` and `move-status` keep their reads: their output carries what the use cases filter out).
- **Adapters** (`crates/adapters/auth-pyloros`, `crates/adapters/postgres`):
  - claim parsing for `drive.operator.read`;
  - `CatalogAdmin` and `ShardAdmin` implement the new ports, with paged queries and per-tenant route counts.
- **HTTP, API types and contract** (`crates/interfaces/http`, `crates/api-types`, `crates/client`, `openapi/rustdrive.json`, `web/src/lib/api/generated/`):
  - `/v1/operator/*` routes, mounted only when enabled;
  - `installPermissions` in `GET /v1/me`;
  - `Operator*` DTOs and an `operator.rs` client module;
  - the regenerated OpenAPI document and web types;
  - rows in the authz matrix.
- **Configuration**: `operator.enabled`, `operator.org_id`, `operator.cache_seconds`, `operator.rate_per_minute` (`docs/operations.md`).
- **TUI** (`crates/tui`):
  - a new shell (`nav`, `theme`, `motion`, `toast`, `help`);
  - screens `home`, `admin/*` and `operator/*`;
  - the `Remote` trait split into area traits, each with a fake and an HTTP implementation;
  - replay and snapshot tests per screen;
  - a release frame-budget test.
- **Binary and build**:
  - `crates/bin/rustdrive` (the feature removed, `tests/tui_feature.rs` rewritten);
  - `justfile`, `crates/tui/README.md`, `.github/workflows/tui.yml`.
- **Docs**:
  - `docs/tui.md`, `docs/architecture.md` (the decision log, D10 text and risk row), `docs/operations.md`, `docs/authz.md`, `docs/pyloros.md`;
  - a new `docs/ops/operator-api.md`;
  - `README.md` screenshots and `ROADMAP.md`.
- **Security review**: the operator permission and the content filter on operator responses are reviewed before merge (tasks A.9 and F.2).

## Non-goals

- **Mutating operator actions.** Starting, aborting or releasing moves, shard add, set and drain, catalog init, rebuild or reconcile, credits grants, and cross-tenant key operations all stay `rustdrive admin ...` commands on a trusted host. The operator API is read-only. A later change may add writes behind a separate permission.
- **Exposing Prometheus `/metrics` through the API.** The observability listener stays loopback (`observability.metrics_addr`, default `127.0.0.1:9464`). The operator overview reads its few figures from the databases and in-process counters (K12).
- **Tenant content in any operator answer**, and any operator access to tenant data endpoints. An operator reads tenant files only as a tenant member, through the ordinary API.
- **A web operator console.** The API is web-ready; a web UI is backlog.
- **A per-tenant storage usage endpoint for members.** None exists today, so Home shows no tenant quota gauge (open question 2).
- **Live per-entry progress of audit verify.** `POST /v1/admin/audit/verify` is one synchronous call (K9).
- **Syntax highlighting inside Markdown, animated images, and terminal queries** for background color or image support (Termite has none of these; K15, K16).
