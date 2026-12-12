# Design

## Context

- **The TUI today** (`crates/tui`, phase 4c, decision D-4c.1) is Elm-style:
  - `State` holds a page (`login`, `browser`, `queue`, `activity`) and an optional modal (`preview`, `share`, `search`, `palette`, `audit`);
  - `update` is pure (no I/O, no clock) and returns `Cmd`s;
  - `runtime.rs` runs each `Cmd` on a Termite worker;
  - views are pure functions of state.
- **Remote access.** All remote access goes through one `Remote` trait (`src/remote/mod.rs`). It has an in-memory fake for `--demo` and tests, and a REST implementation over `rustdrive-client` (`src/remote/http/<area>.rs`).
- **Keys.** Key bindings live in `src/keys.rs` (`BINDINGS`). The palette and `docs/tui.md` are generated from that table (`tests/keys_doc.rs`).
- **Tests.** Every screen has replay tests with styled-frame snapshots (`tests/replay_<screen>.rs`). `tests/e2e_smoke.rs` runs against a served node.
- **The client** (`crates/client`) already wraps every tenant-admin endpoint:
  - `admin.rs`: audit, verify, jobs, keys;
  - `groups.rs`, `webhooks.rs`;
  - `hooks.rs`: hooks, bindings, egress;
  - `publishing.rs`: remote pinning, credits, anchoring, sites;
  - `access_keys.rs`: access keys, bucket aliases;
  - `changes.rs` with `watch_changes`: the raw SSE stream.
- **Operator data** is reachable only from `rustdrive admin ...` (`crates/bin/rustdrive/src/admin/`):
  - `shard list` reads `TenantDirectory::shards()` and `CatalogAdmin::tenant_counts()`;
  - `tenant list|show` read `CatalogAdmin::placements()`, `TenantDirectory::by_org()` and `CatalogAdmin::moves_of()`;
  - `tenant move-status` uses `TenantMoves::status()`;
  - `report usage|jobs|audit` fan out `ShardAdmin::usage()`, `job_backlog()` and `audit_states()` through `tenancy::reports::fan_out` with `SHARD_TIMEOUT` (10 s) and partial results;
  - `catalog` commands read `CatalogAdmin::routes()`.

  `CatalogAdmin` and `ShardAdmin` are concrete Postgres types (`crates/adapters/postgres/src/catalog/admin.rs`, `shard_admin.rs`). They are not application ports.
- **Authorization.**
  - Permissions are per organization. `ClaimMapper` (`crates/adapters/auth-pyloros/src/claims.rs`) maps `org_roles`/`org_permissions`, falling back to the top-level `roles`/`permissions` claims for the primary organization only (`effective_grants`, `crates/application/src/auth/mod.rs`).
  - `Role::Admin` maps to `Permission::ALL` (`auth/roles.rs`).
  - Admin routes use `RequireScope<Admin, P>`. Denials become `authz.denied` events (A5).
  - A token without role claims gets 503 `role_claims_missing`.
- **Scopes.** `rustdrive login` asks for `DEFAULT_SCOPE` (`crates/client/src/auth/session.rs`). That scope excludes `rustdrive:admin`, so today a CLI or TUI session cannot call any `/v1/admin/*` route.
- **What Termite offers.** Termite at the pinned `v0.2.0` / `e21df83` offers what the console needs, with the gaps listed in K2. It has no Elm runtime of its own: the app drives `Session::submit`/`draw`/`poll`, timers (`schedule_timer`), workers and a headless session with a virtual clock (`advance_clock`).

This design relies on these architecture decisions in `docs/architecture.md`:

| Decision | What it says |
| --- | --- |
| D1 | Hexagonal core: the TUI and operator routes call use cases |
| D4 | Pyloros owns identity and RBAC |
| D10 | The TUI is on Termite; the CLI styles with Termite since visual-refresh |
| D-4c.1 | Elm-style TUI |
| D-4c.2 | Termite pinned by tag and commit |
| T4 | Routes reach services only through the tenant router |
| T20 | Operator commands and cross-shard reports |
| S10 | Readiness probes |
| S12 | Metrics contract |

## Goals / Non-Goals

**Goals**
- A console that is pleasant and fast on an 80×24 terminal and scales to large ones.
- Every tenant-admin feature of the REST API in the console.
- A read-only operator view that works remotely.
- An operator API that cannot leak tenant content or be reached by a tenant admin.
- Tests that are as deterministic as phase 4c's.

**Non-goals**: see [proposal.md](proposal.md#non-goals). Mutating operator actions stay CLI-only.

## Decisions

### K1 Navigation: sections, sub-tabs, one modal layer

- **Routes.** `State.page: ScreenId` becomes `State.route: Route { section: Section, tab: usize }` with five sections:

  | Key | Section | Sub-tabs |
  | --- | --- | --- |
  | `1` | Home | none |
  | `2` | Files | Browser, Transfers |
  | `3` | Activity | Feed, Calendar |
  | `4` | Admin | Jobs, Keys, Groups, Audit, Egress, Webhooks, Hooks, Credits, IPFS, Buckets, Access keys, Sites |
  | `5` | Operator | Overview, Shards, Tenants, Moves, Usage, Jobs |

- **Layout.** Sections show as a tab strip on top (`PaneMode::Tabs` with the animated `TabTrack`). On terminals 100 columns or wider, a sidebar lists the active section's sub-tabs. Below that width the sub-tabs become a second tab strip. `Ctrl+b` hides the sidebar.
- **Hidden sections.** A section the caller can use none of is not shown (K8): Admin without any admin capability, Operator without `drive.operator.read`. Number keys keep their meaning, so `5` always means Operator. A hidden section's key shows a notice saying why.
- **Modals.** There is one modal layer, as today. Preview, share, search, palette, help, confirmations and forms are modals. Opening a modal over a section keeps the section's state.
- **Login.** Login stays a full-window page outside the sections.
- **Home first.** The TUI opens on Home (a change to the "Launch and authentication" requirement). `--start files` reproduces the old start.

### K2 Termite building blocks

| Need | Termite (at `e21df83`) | Notes |
| --- | --- | --- |
| Sections and sub-tabs | `Node::panes(.., PaneMode::Tabs, ..)`, `with_tab_track`, `Split` for the sidebar | The tab track animates, unless reduced motion is on |
| Tables | `Widget::table(Table::new(..))`, `TableSort`, `TableRowStyles` | Single cursor only: marks stay in app state (as the browser does). All rows are held in memory: K19 caps them |
| Throughput and usage charts | `Chart` / `ChartPresentation` with `SeriesKind::{Line, Bar}`, `MarkerMode::Braille` | Bar charts for usage per shard |
| Sparklines | `Node::sparkline`, `sparkline_buckets` | Activity per minute |
| Gauges and progress | `ProgressBar::with_gradient`, `LineGauge`, `ProgressKind::{Gauge, Busy}` | Gradient stops come from theme tokens |
| Motion | `Node::animated`, `Motion`, `Easing`, stylesheet `transition` | `Session::set_reduced_motion` exists; nothing detects the setting (K16) |
| Markdown | `MarkdownView` | Already used by the preview; no code highlighting, no images |
| Images | `Node::image`, `ImageView`, `ImageProtocol::{Auto, Kitty, Iterm2, Sixel, Cells}`, `ImageCellMode::HalfBlock` | Detection reads environment variables only (K17) |
| Editors | `Editor` (`EditMode::Field`/`Document`, `syntax: Some(EditorSyntax::Json)`, `read_only`, `mask`) | Forms, JSON views, the egress list |
| Choices | `Choice` (`Checkbox`, `Switch`, `Select`, `MultiSelect`) | Filters and form fields |
| Calendar | `Calendar`, `CalendarEventStyle` | Activity by day, anchoring dates |
| Links | `TextTarget::Link`, `Session::set_hyperlinks` | Share links, site URLs, Arweave transactions |
| Themes | `set_stylesheet`, `ThemePalette::built_in`, `register_theme`, `switch_theme`, `ColorPolicy` (`NO_COLOR`) | No high-contrast theme and no background detection in Termite (K15) |
| Toasts | `Notification`, `Session::notify` | We keep toasts in state instead (K17) |
| Overlays | `push_screen(.., ScreenKind::Modal{..})`, `Overlay` | Help and confirmations |
| Mouse | `InputModes { mouse, .. }`, `poll_click`, `PointerKind::Wheel` | K3 |
| Tests | `termite::testing::{Pilot, Snapshots, assert_snapshot!}`, headless `advance_clock` | K21 |

Missing from Termite and worked around here:
- no multi-row table selection;
- no lazy table source;
- no high-contrast theme;
- no terminal background or image-capability query;
- no reduced-motion detection;
- no highlighting in Markdown code blocks.

Termite types stay confined to `runtime.rs` and the `view` functions, as in phase 4c.

### K3 Keyboard map and mouse

- **Global keys** (in `BINDINGS`, scope `Global`):

  | Key | Action |
  | --- | --- |
  | `1`–`5` | Sections |
  | `[` / `]` | Previous / next sub-tab |
  | `:` | Palette |
  | `/` | Search |
  | `?` | Help overlay |
  | `Ctrl+b` | Sidebar |
  | `Ctrl+t` | Cycle the theme |
  | `Ctrl+r` | Refresh the visible screen now |
  | `q`, `Ctrl+c` | Quit |
  | `Esc` | Close or go back |

- **Moves.** The phase-4c keys move with their screens. Transfers was `2` and is now `2` then `]`, or `:transfers`. `keys_doc.rs` regenerates the docs table, so it stays the single listing.
- **List keys.** List screens share `j`/`k`, `g g`/`G`, `PageUp`/`PageDown`, `Enter` (open detail), `f` (filter), `s` (sort by the column under the cursor; Termite `TableSort`) and `r` (reload).
- **Action keys.** Each screen's actions use mnemonic letters (`R` requeue, `x` delete or revoke, `a` add, `e` edit). The palette lists each one with the capability it needs.
- **Mouse** is on by default and off with `--no-mouse` (keeps the terminal's own text selection):
  - click a tab, sidebar entry or row to select it;
  - double-click to open;
  - the wheel scrolls.

  Every mouse action has a key equivalent. Replay tests drive both (`Pilot::click`).
- **Text entry.** Prompts and forms keep phase 4c's rule: plain characters are text there.

### K4 Time and ticks without breaking purity

- `update` still reads no clock. The runtime schedules one repeating Termite timer and posts `Msg::Tick(Instant)`:
  - every 250 ms while idle;
  - every 33 ms while a transition runs (K16) or a progress bar is animating.
- `Tick` is the only source of time. It:
  - advances animations, toast expiry and relative times ("3 s ago");
  - finds due refreshes (K7) and returns their `Cmd`s.
- Tests drive ticks through the headless clock (`advance_clock`) and assert frames.
- An idle console with no due refresh and no animation produces no `Cmd` and no redraw (`Changes` empty). It costs no CPU beyond the timer.

### K5 Home dashboard

A grid (`Grid` with `Track::Fraction`) of tiles. Each tile loads on its own, shows a skeleton while loading, and shows its own error. Tiles the caller cannot use are left out (K8).

| Tile | Source | Who sees it |
| --- | --- | --- |
| Recent files (10) | `GET /v1/files?q=modified > "<now−7d>"&pageSize=10` (newest change first, readable nodes only) | Everyone |
| Transfer throughput | The TUI's own transfer queue: bytes per second over the last 5 min, up and down as two line series | Everyone |
| Activity | Sparkline of change-feed events per minute over the last 60 min, counted since the TUI started (the feed does not answer history by time); the last 5 events | Everyone |
| Alerts | Built from the other tiles (below) | Everyone |
| Jobs health | `GET /v1/admin/jobs?state=dead&pageSize=1` and `?state=queued`: dead count (shows "100+" past one page), oldest queued age | `drive.admin.jobs` + `rustdrive:admin` |
| Keys and audit | `GET /v1/admin/keys` (active KEK version, rotation state and DEKs re-wrapped); last `audit verify` verdict of this session | `drive.admin.keys` / `drive.admin.audit` |
| Install | `GET /v1/operator/overview`: shard readiness dots, tenants, unfinished moves, job backlog, usage gauge across shards | `drive.operator.read` |

- **Alerts** are derived on the client and never invented. Each alert names its source and links to its screen:
  - dead jobs;
  - a failed rotation;
  - a failed verification;
  - an unavailable shard;
  - a move with an abort requested;
  - a webhook auto-disabled. This one appears only when the Webhooks screen has loaded it; Home does not poll every webhook.
- **No tenant quota gauge.** No tenant-facing endpoint reports usage or quota (`TenantUsage.quota_bytes` exists only in the shard report). Home shows no tenant gauge, and the operator usage gauge is the only storage gauge (open question 2).

### K6 Remote: area traits, one fake and one HTTP implementation per area

- **The split.** `Remote` becomes a supertrait of area traits: `trait Remote: DriveRemote + AdminRemote + OperatorRemote + FeedRemote`.
  - `DriveRemote` holds today's file, content, sharing, search and transfer methods.
  - `AdminRemote` holds tenant admin.
  - `OperatorRemote` holds `/v1/operator/*`.
  - `FeedRemote` holds the change feed and watch.

  Each area has its own fake (`remote/fake/<area>.rs`) and HTTP implementation (`remote/http/<area>.rs`).
- **Why split.** Rust allows one `impl Remote for HttpRemote`, so today `remote/http/mod.rs` forwards every method. With area traits, streams C and D each implement their own trait in their own files, and the blanket `impl<T: DriveRemote + ...> Remote for T` never changes.
- **View models.** View-model types live with their area (`remote/admin/types.rs`, `remote/operator/types.rs`). Screens never see `rustdrive-api-types`, so an API change is absorbed in `remote/http`.
- **The demo fake** gets a coherent sample install:
  - 3 shards, one draining and one unready;
  - 40 tenants;
  - one online move in `catching_up`, one fenced move done, one aborted;
  - jobs in every state;
  - two groups, webhooks with failed deliveries, a hook with runs.

  `--demo` grants every permission and `installPermissions`, so the demo shows every screen.

### K7 Refresh strategy

- **Activity and Home: the SSE stream.**
  - `FeedRemote::watch` opens `GET /v1/changes/watch` with the cursor file of phase 4c (`$XDG_STATE_HOME/rustdrive/cursor-<tenant>-tui`), resuming with `Last-Event-ID`.
  - Events go to the feed, the sparkline and Files: an event on the open folder re-lists it, debounced 500 ms.
  - If the stream fails (refused, 429 from the per-principal limit of 10, unreachable), the feed falls back to phase 4c's polling follower with its backoff (1 s doubling to 10 s; failures 5 s doubling to 60 s, or `Retry-After` when longer). It tries the stream again after 60 s.
  - One stream per TUI.
- **Admin and operator screens: polling while visible.**
  - Each screen declares an interval, for example: jobs 5 s; keys 10 s while a rotation runs, else 60 s; deliveries 15 s; operator overview, shards and moves 5 s; tenants and usage 60 s.
  - A refresh runs only while its screen is visible, the terminal has focus (Termite focus events; assumed focused when the terminal does not report focus), and no request of that screen is in flight (single-flight).
  - Failures back off ×2 up to 5 min and honour `Retry-After`.
  - A 403 stops that screen's polling until the user retries (`Ctrl+r`).
  - `Ctrl+r` refreshes at once, but at most once per second.
- **Server side.** The operator routes cache each answer per path and query for `operator.cache_seconds` (default 5), single-flight per key, and rate-limit per subject (`operator.rate_per_minute`, default 120, through the existing `RateLimiter` port). Several open consoles therefore cost one fan-out per 5 s.
- **Budget.** With every section open, one TUI makes at most about 1 request per second on average.

### K8 Permissions in the UI

- **The capability model.** At sign-in and on `r`/`Ctrl+r`, the TUI reads `GET /v1/me`: roles, permissions, scopes, and the new `installPermissions` (K11). From these it computes a `Capabilities` value. Each binding and each screen declares its need as a `Need`:
  - `Permission(&str)`;
  - `Role("admin")` (egress, credits, remote pinning, bucket aliases and anchoring check the tenant admin role, not a permission);
  - `Scope("rustdrive:admin")`;
  - `Install("drive.operator.read")`.
- **Hide vs disable.**
  - A section or action whose permission, role or install permission is missing is **hidden**: phase 4c's rule for audit verify, extended.
  - An action whose only missing need is the `rustdrive:admin` **scope** is **shown disabled**, with the reason "sign in with `rustdrive login --admin` or `Shift+L` on the sign-in page". This is the one case a user can fix on their own.
  - The help overlay and the palette say why: "Requeue (needs `drive.admin.jobs`)".
- **The server still decides.**
  - A 403 from a shown action is displayed, and the capability is refreshed from `/v1/me`.
  - A 503 (`role_claims_missing`, `unavailable`) never hides anything (phase 4c error table).
  - The operator section appears only from `installPermissions`, never from guessing at roles.

### K9 Admin screens

Each screen is `screens/admin/<name>.rs` with its own `State`, `Msg`, `Cmd`, `update`, `view`. All lists page with the API's `pageToken` and load more at the end of the table.

| Screen | Endpoints | Widgets and behaviour |
| --- | --- | --- |
| Jobs | `GET /v1/admin/jobs?state&kind`, `POST .../requeue` | Table (kind, state, attempts/max, run at, updated, last error); state `Select` (queued, running, dead, done), kind filter; live refresh 5 s; `R` requeues a dead job after a one-key confirm; `Enter` shows the error in full |
| Keys | `GET /v1/admin/keys`, `POST /v1/admin/keys/rotate`, `POST /v1/admin/keys/shred` | Panel: cipher, active KEK version, the latest rotation (`state`, from and to version, DEKs `rewrapped` so far; `KeyRotation` reports no total, so a busy indicator with the count, not a gauge); `o` rotate (confirm); `S` shred: a typed confirmation (K10) |
| Groups | `/v1/admin/groups`, `.../members`, `PUT`/`DELETE .../members/{subject}` | Split: groups table and members table; `a` add group or member (form), `x` remove (confirm) |
| Audit | `GET /v1/admin/audit?from`, `POST /v1/admin/audit/verify`, `GET`/`PUT /v1/admin/audit/anchoring`, `GET /v1/admin/audit/export` | Log table by sequence with jump to a sequence; `v` verify (from the start or the cursor's sequence) with a busy indicator and elapsed time, then the verdict: entries and checkpoints checked, first failed sequence, anchor check; an anchoring panel (switch, interval, latest anchors with OSC 8 links to their Arweave transactions); `E` exports to a local file chosen in a prompt, streamed with progress |
| Egress | `GET`/`PUT /v1/admin/egress-allowlist` | An `Editor` (one host per line) with a diff against the stored list before save; server validation errors inline |
| Webhooks | `/v1/webhooks`, `/{id}/deliveries`, `/{id}/replay` | Subscriptions table (target URL as a link, filter, `status`, `failingSince`, `disabledReason`); deliveries per subscription (time, kind, status, attempt, response code, error); `p` replay from a cursor; create and edit forms; the secret shown once at creation, like share links |
| Hooks | `/v1/hooks`, `/{id}/runs`, `/{id}/test`, `/v1/hook-bindings` | Components table, runs per component, bindings (fail open or closed `Switch`); `t` test with a JSON payload in an `Editor` (`EditorSyntax::Json`). Uploading a component reads a local `.wasm` file |
| Credits | `GET /v1/admin/credits` | Balance in winston and AR, and the ledger table; no writes (grants stay CLI) |
| IPFS | `GET`/`PUT /v1/admin/ipfs/remote-pinning` | Settings form; the token field masked; never shown back |
| Buckets | `/v1/admin/bucket-aliases` | Table, create (name and folder picked in a browser modal), delete |
| Access keys | `/v1/access-keys` | The caller's keys: create (the secret shown once, with copy over OSC 52), revoke |
| Sites | `GET /v1/sites` | Table with OSC 8 links to each site; `Enter` opens the folder in Files |

- **Audit verify progress.** Audit verify is one synchronous request, so the console cannot show per-entry progress. It shows `ProgressKind::Busy`, the elapsed time, and the chain head (from the last page of `GET /v1/admin/audit`) as the size being checked. Real progress needs a server change (non-goal).
- **Admin data stays in memory.** It is never written to disk. The only exception is an audit export the user explicitly saves.

### K10 Dangerous actions need typed confirmation

| Action | Confirmation |
| --- | --- |
| Tenant shred (`ShredRequest { target: tenant, confirmTenantId }`) | The user types the tenant ID shown on screen. That typed value is sent as `confirmTenantId`, so the server's own check applies |
| Blob shred | The user types the version ID |
| Group, webhook, binding, alias or access-key deletion, requeue, rotate | A one-key `y` confirmation in a modal that names the target |

- A typed confirmation can never be pasted from the screen: the field refuses bracketed paste.
- After 60 s of no input the confirmation closes and is cancelled.
- The UI never retries a mutating request automatically. A failure leaves the form open with the error.

### K11 Operator authorization

This is the security core of the change.

1. **Separate type.** `drive.operator.read` is an `InstallPermission` in the domain. It is not a `Permission` variant.
   - `Permission::ALL` and the role table (`roles::role_permissions`: `Role::Admin => &Permission::ALL`) therefore can never grant it, and no product role implies it.
   - `RequireScope<_, P>` markers cannot name it by mistake.
2. **Parsing.** `ClaimMapper` parses install permissions from the same claims as product permissions: `org_permissions[org]`, and top-level `permissions` as the primary organization's fallback. The name is accepted bare or with the roles-client prefix; any other prefix is dropped. `Grants` gains `install: BTreeSet<InstallPermission>`. Roles never contribute.
3. **One operator organization.** The grant counts only in `operator.org_id`, one configured organization: the installation owner's staff organization. It is computed when the identity is a member of that organization (`orgs` or `primary_org`) and `effective_grants(identity, operator_org).install` contains `OperatorRead`. Effects:
   - a tenant admin who can assign permissions inside their own organization in Pyloros cannot make themselves an operator;
   - the grant does not depend on the organization the request selected.
4. **Scope.** The `rustdrive:admin` scope is required, as for `/v1/admin/*`. A stolen sync-client token (read and write scopes) is not enough.
5. **Off by default.** `operator.enabled = false` by default. When off:
   - `/v1/operator/*` is not mounted and answers 404 `not_found`, like any unknown path;
   - `/v1/me` never lists the permission.

   When on, `operator.org_id` is required and validated at startup (the node refuses to start without it).
6. **Fail closed.** Undetermined answers are 503 with `Retry-After`, never a 200 with less data or a 403:
   - role claims missing: 503 `role_claims_missing`, from the existing authenticator path;
   - identity provider or JWKS unreachable: 503 `unavailable`, existing.

   The permission decision reads only the token, so the catalog plays no part in it. An authorized operator whose answer cannot be computed because the catalog is unreachable also gets 503 `unavailable` with `Retry-After`, from the use case. A shard that does not answer is not an authorization question either. It is reported in `shardsFailed` with the other shards' rows, as `rustdrive admin report` does.
7. **The context.** The `RequestContext` gains `install_permissions: BTreeSet<InstallPermission>`, set by the `Authenticator`, which receives the operator configuration. The `Authenticator` still selects and resolves the request's tenant as for any call, so a denial is written as an `authz.denied` event (needed `drive.operator.read`) in that tenant's audit log (A5).
8. **The extractor.** A new extractor, `RequireOperator`, checks in order: scope, then install permission. It hands the route `OperatorServices`, never `TenantServices`. Operator routes therefore cannot reach a tenant's use cases, and tenant routes cannot reach operator ports.
   - *As built:* `AppState` has no operator field. `router_with_operator` takes `Option<Arc<OperatorServices>>` and, when it is `Some`, mounts the operator routes with the services as an `axum::Extension` layer on those routes alone. With `None` (disabled) the routes are not mounted. The separation is the same, and stronger: the services are not even reachable through the state a tenant route receives.
9. **Operator reads are logged.** Each one writes an `info` log line ("operator read"): subject, route, status and outcome, inside the request's span, which carries the request ID and path. A metric is incremented: `rustdrive_operator_requests_total{endpoint, outcome}`, added to `deploy/observability/metrics.yaml`. They do not write tenant audit events: they read no tenant's content and belong to no tenant (open question 3).
   - *As built:* the line does not name the operator organization. It is one constant of the node's configuration, the same on every line, so logging it adds nothing.
10. **Pyloros setup.** `docs/pyloros.md` documents how to define `drive.operator.read` on the roles client and grant it in the operator organization. `deploy/pyloros` gains the permission definition and an `operator` role that grants only it. `tests/pyloros/authz_matrix.py` creates a tenant and an operator organization, grants the `operator` role to one account in the operator organization and to a tenant admin in their own, and runs the `authz_matrix.rs` operator table on their real tokens through `PylorosAuth` and `ClaimMapper` (observed: Pyloros puts the bare name in `org_permissions[<org>]`, also for a non-primary organization).

**Rejected alternatives**
- *A product `Permission::OperatorRead`.* Every org admin would get it through `Permission::ALL`.
- *An allowlist of subjects in configuration.* It duplicates identity management outside Pyloros and does not survive a user's removal from the organization. It is kept as a possible extra layer (open question 1).
- *A separate operator token audience.* It needs a second OAuth client and a second sign-in, for no gain over the scope and organization checks.

### K12 Operator endpoints

All endpoints are `GET` and need `rustdrive:admin` plus `drive.operator.read` in the operator organization (K11). Every answer carries `generatedAt`. Fan-out answers also carry `shardsFailed: [{shard, reason}]`. Lists page with the API's signed `pageToken`, bound to the caller's tenant and the query as today (`PageTokens`, `QueryBinding`), with `pageSize` 1–500, default 100.

| Path | Answer (summary) | Source |
| --- | --- | --- |
| `/v1/operator/overview` | `shards {active, draining, retired, ready, unready}`, `tenants {provisioning, active, moving}`, `moves {unfinished, byStep{step: n}}`, `jobs {queued, running, dead, oldestDueSeconds}` across shards, `audit {failed, neverVerified}`, `usage {bytes, blobs, quotaBytes}` across shards, `node {version, roles, startedAt, uploadBytes, downloadBytes}`, `shardsFailed` | `TenantDirectory::shards`, `OperatorCatalog::tenant_counts`/`placement_counts`, `MoveStore::unfinished`, `ShardReports::{job_backlog, usage, audit_states}` (fan-out), node counters (K13) |
| `/v1/operator/shards` | Per shard: `id`, `state`, `acceptsTenants`, `weight`, `tenants`, `ready` (`true`/`false`/`null` when not configured on this node), `reason` (the probe's error code, no connection details) | `TenantDirectory::shards`, `OperatorCatalog::tenant_counts`, the node's `shard:<id>` probes (S10) under `api.probe_timeout_ms` |
| `/v1/operator/tenants?shard&state&pageSize&pageToken` | Per tenant: `tenantId`, `orgId`, `shard`, `epoch`, `state`, `bytes`, `blobs`, `quotaBytes` (`null` when its shard failed), `routingKeys {shareLink, fileRequest, accessKey, siteSlug}` (counts) | `OperatorCatalog::placements_page`, `route_counts`, `ShardReports::usage_of(tenants)` grouped per shard |
| `/v1/operator/tenants/{orgId}` | The placement plus `shortId`, usage, audit state (`headSeq`, `verifiedSeq`, `verifiedAt`, `status`, `failedSeq`), moves (newest first, at most 20) | `TenantDirectory::by_org`, `ShardReports::{usage_of, audit_states_of}`, `OperatorCatalog::moves_of` |
| `/v1/operator/moves?state=unfinished\|finished\|all&pageSize&pageToken` | Per move: `id`, `tenantId`, `orgId`, `from`, `to`, `mode`, `verifyMode`, `step`, `steps` (the mode's step sequence), `stepIndex`, `startedAt`, `stepStartedAt`, `finishedAt`, `fenceAttempts`, `estimateSeconds`, `abortRequested`, `error` | `OperatorCatalog::moves_page` |
| `/v1/operator/moves/{moveId}` | The same, plus `fencedAt`, `force`, `leaseHeld` (boolean), `startedBy`, a verification summary (`tablesChecked`, `tablesDiffering`, from the per-table `matches` the verifying step records), and for online moves `syncRestarts` and pass-1 progress (`pass1Chunks`) | `MoveStore::get` |
| `/v1/operator/usage?top` | Per shard: `bytes`, `blobs`, `tenants`; the `top` (1–100, default 20) tenants by bytes across shards | `ShardReports::usage` (fan-out) |
| `/v1/operator/jobs` | Per shard and kind: `queued`, `running`, `dead`, `oldestDueSeconds` | `ShardReports::job_backlog` (fan-out) |

- **Errors.**
  - An unknown `orgId` or `moveId` is 404, the same for every operator.
  - Malformed parameters are 400.
  - Every route sits under the operator extractor. No operator route resolves a tenant's services.
- **`steps`/`stepIndex`.** These come from one domain function, `MoveStep::sequence(mode)`, also used by the CLI's rendering, so the TUI never hard-codes the phase lists. The online sequence is `planned … post_verifying, cleanup_pending, done`. The fenced sequence is `planned, preparing, fencing, draining, copying, verifying, cutting_over, cleanup_pending, done`. `aborted` is a terminal state outside the sequence.
- **`leaseHeld`.** Replaces `lease_owner`: the owner string names a node.
- **Raw JSON is never returned.** `verification` and `replication` are reduced to the fields above. `replication` holds publication, subscription and slot names. Worse, pass 1's checkpoints (`pass1.after`, `range.through`) hold primary-key values of tenant rows (`crates/application/src/tenancy/moves/online/pass1.rs`), so returning the raw JSON would leak tenant data.
- **No replication lag.** Live lag is not recorded on the move. It exists only as the L18 Prometheus metrics of the worker that runs the move, so the move detail does not show it (open question 6).

### K13 Operator use cases and ports; the CLI reuses them

- **New application ports.** Both are service ports outside any shard transaction, like `TenantDirectory`.
  - `ports/operator_catalog.rs`: `OperatorCatalog` with `tenant_counts`, `placement_counts`, `placements_page(filter, page)`, `route_counts(tenants)`, `moves_page(filter, page)`, `moves_of(tenant)`. Implemented by the Postgres `CatalogAdmin` (new paged queries; `route_counts` is `SELECT tenant_id, kind, count(*) ... GROUP BY`, which never reads keys).
  - `ports/shard_reports.rs`: `ShardReports` with `usage`, `usage_of(tenants)`, `job_backlog`, `audit_states`, `audit_states_of(tenants)`. Implemented by `ShardAdmin` (it already has the first three; the `_of` variants add a `tenant_id = ANY($1)` filter). Reached per shard through `tenancy::reports::fan_out` with a 5 s timeout for the API (`SHARD_TIMEOUT` stays 10 s for the CLI).
- **New use cases** in `application/src/operator/`: `overview`, `shards`, `tenants`, `tenant`, `moves`, `move_detail`, `usage`, `jobs`. Each takes an `OperatorContext`, built only by the `RequireOperator` extractor or by a CLI constructor that does not exist in the HTTP crate, plus `OperatorServices`. Each returns the DTO-shaped domain values of K12. The use cases are where the content filter lives (K14).
- **The CLI uses them too.** `rustdrive admin shard list` and `tenant list|show` call the same use cases through a CLI-side `OperatorServices` built from configuration. Their output stays byte for byte the same; their existing tests guard that.
  - *As built, not moved:* `tenant move-status` and `report usage|jobs|audit` keep their own reads. Their byte-for-byte output contradicts K14: `move-status` prints the raw verification record and follows the move's replication state, and `report audit` prints each tenant's `failure_reason` and residency, streaming each shard's rows as it answers. The use cases drop exactly those fields, so routing the commands through them would change the output or put tenant-adjacent data back into the use cases that serve the API. The commands run on the server's configuration with no token, so K14 does not bind them.
- **Wiring.** `crates/bin/rustdrive/src/wiring/operator.rs` builds `OperatorServices` from `NodeShards`: the catalog, every served shard's `ShardAdmin`, the probes and the directory. It does so only for the `api` role with `operator.enabled`.
- **Node counters.** `application::metrics` keeps two process-wide `AtomicU64` totals next to the `metrics` facade calls in `record_upload`/`record_download`, and a start time. They are read by `overview.node`. This node-local data is labelled as such: behind a load balancer each answer describes whichever node served it. The TUI shows the node's version and start time so the user can tell answers apart.

### K14 No tenant content in operator answers

- **Allowlisted DTO fields.** Operator DTOs (`crates/api-types/src/operator.rs`) carry only:
  - IDs: tenant UUID, organization ID, shard ID, move UUID;
  - counts, byte sizes, epochs, enums and timestamps;
  - error codes and reasons produced by Rustdrive.

  They have no field for a node, file, label, metadata, group, webhook, hook, site or link name, no routing key, no user subject other than `startedBy` (an operator's own `cli:<user>` or subject), and no URL.
- **Bounded reasons.** `reason`/`error` strings are bounded at 300 characters. They come from `ShardFailure.reason`, which already strips connection details, the probe error code, or the move's recorded error.
- **A schema test** walks the OpenAPI schemas of every `/v1/operator/*` response and fails on any property outside an allowlist checked into the test. Adding a field therefore needs a reviewed allowlist change.
- **A seeded-content test** seeds every tenant table with a marker string and asserts no operator response contains it. It runs over the in-memory fakes and over Postgres with two shards.

### K15 Themes

- **Three themes** in `crates/tui/src/theme.rs`, written as Termite stylesheets with tokens shared by every view:
  - `dark` and `light` extend Termite's built-in palettes with Rustdrive's accent tokens from `web/src/app.css` (visual-refresh V1), so the TUI matches the web app;
  - `high-contrast` is registered through `register_theme`: pure black and white with a yellow accent, no dim text, and state shown by glyphs as well as color.
- **Choosing.** `--theme auto|dark|light|high-contrast`, or `theme` in `~/.config/rustdrive/tui.toml`; `Ctrl+t` cycles and saves. `auto` uses the terminal's `COLORFGBG` background hint when present, else `dark`. Termite cannot query the terminal (OSC 11), and adding a query is out of scope.
- **Color policy.** `NO_COLOR` keeps Termite's monochrome policy: themes then change only emphasis.
- **Contrast check.** A unit test checks WCAG AA contrast of text and accent tokens against each theme's background, as the web token test does.

### K16 Motion and reduced motion

- **Where motion is used.** Section and sub-tab switches slide 120 ms (`Motion` with `Easing::EaseOut`); the tab track animates; gauges ease to new values over 200 ms; new rows in live tables fade in through a foreground transition; toasts slide in. Nothing loops except the busy indicator.
- **Reduced motion** (`--reduced-motion`, `reduced_motion = true` in `tui.toml`, or the `RUSTDRIVE_REDUCED_MOTION` environment variable) calls `Session::set_reduced_motion(true)`, and the app then starts no transitions: changes appear at once. It is also on by default when `TERM=dumb` or `TERM=linux` (no truecolor, slow redraw).
- **Snapshots.** Snapshot tests run with reduced motion off and advance the headless clock past each transition, so they test the end frames. One replay test per transition checks a mid-transition frame.

### K17 Images, links, toasts and help

- **Images.**
  - The preview shows `image/png` and `image/jpeg` files of at most 8 MiB inline with `ImageView` (`ImageFit::Contain`, alt text from the file name).
  - The content is read once into memory with `GET /v1/files/{id}/content`, the same request as a download, and never written to disk.
  - The protocol comes from `ImageProtocol::detect()`: Kitty, iTerm2, Sixel, or cells under tmux or screen. `--images off|cells|auto` overrides it. The cell fallback is `ImageCellMode::HalfBlock`.
  - Other binary files keep phase 4c's rule (C9): no content download. This narrows C9 for images only, and the "Preview" requirement is modified accordingly.
- **Links.**
  - OSC 8 is on (`Session::set_hyperlinks(true)`) unless `--no-links` is given or `TERM=dumb`. Share links, file-request links, site URLs, webhook targets and Arweave transactions are links.
  - Secrets are never links: share-link URLs appear only once, as today.
- **Toasts.**
  - Toasts are state (`State.toasts`, each with a level, text and expiry tick), rendered as an overlay layer by the pure view, so snapshot tests see them.
  - They replace the single notice line for success and info messages. Warnings and errors stay on the notice line too until the next key, as today.
  - At most 3 toasts are visible; info expires after 4 s.
- **Help overlay (`?`).** A modal with three columns: global keys, the screen's keys, and the screen's needs with their status (held, missing and why). It is generated from `BINDINGS` like the palette.

### K18 Error handling

- **Phase 4c's `RemoteError` classification stays.** Unauthenticated returns to sign-in. Forbidden, NotFound, Unavailable, RateLimited, Rejected, Unreachable/Protocol and Local keep their meanings.
- **Per-tile and per-screen errors.** Errors show where they happen: a failing tile shows its error and a retry key, and the rest of the dashboard keeps working.
- **Stale data is kept and marked.** Unavailable or rate-limited operator data keeps the last answer with a "stale since <time>" badge.
- **Partial results.** `shardsFailed` turns the failed shards' cells grey with the reason, never empty or zero.
- **404s.** A 404 from an operator route on a server where the operator API is off hides the Operator section and says why once: "the server's operator API is off".
- **Forms.** Every form shows validation errors inline and keeps the input, as phase 4c's share form does.

### K19 Performance

- **Frame budget.** Building the view and rendering a frame of Home or of a 500-row table takes at most 8 ms in a release build at 200×60. This is checked by a release-build test (`tests/frame_budget.rs`) run by `tui.yml`; a debug run only checks it finishes within 1 s, as the CLI's `styling-budget` does. Termite's `devtools::FrameTiming` reports render and flush time in the test.
- **Memory caps.** Tables hold at most 2,000 rows. Loading more drops the oldest page and says so. The feed keeps 200 events (as today). Sparkline and chart buffers are fixed rings (60 and 300 points).
- **Redraw cost.** Nothing re-renders on a tick without a visible change. Live tables patch rows through `Session::update` when only cells changed, rather than resubmitting the tree.

### K20 The `tui` feature is removed

- **Code.**
  - `crates/bin/rustdrive/Cargo.toml` makes `rustdrive-tui` a normal dependency and drops `[features] tui`;
  - the three `#[cfg(feature = "tui")]` in `main.rs` go;
  - `tests/tui_feature.rs` becomes `tests/tui_command.rs`: `--help` lists `tui`, and `tui` without a server exits with the explanation, before touching the terminal.
- **Why the feature can go.** C11 (phase 4c) kept the feature off only "to keep server and CLI-only builds free of Termite's dependencies". Since visual-refresh V5 every build links Termite through `rustdrive-cli`, so the feature only hides a subcommand. Server crates stay Termite-free: `cli.yml`'s `termite-free` job, unchanged, checks the domain, application, API types, crypto, adapters, interfaces and `rustdrive-client`. `scripts/check_dependency_direction.py` still forbids `rustdrive-cli → rustdrive-tui`.
- **CI** (`.github/workflows/tui.yml`):
  - the `release-build` matrix becomes one job: a release build, `--help` lists `tui`, clippy, the `tui_command` test and the frame-budget test;
  - the `smoke` job stays and gains the console checks of K21;
  - the `termite-free` job of `tui.yml`, which checked that the default build resolves no `rustdrive-tui`, is deleted.
- **Build tooling.** `justfile` drops `--features tui` (lines 34 and 188), as do `crates/tui/README.md` and `docs/tui.md`.
- **Container images.** Images built with default features now contain the TUI. It reads no server configuration and opens only with a terminal, so it adds code but no attack surface to a server node. The binary size growth is measured and reported in the PR.
- **Decision log.** `docs/architecture.md` gets a decision-log row ("tui feature removed; C11 obsolete since V5") and updates the D10 text, the layout comment and the risk row.

### K21 Testing

| Layer | Tests |
| --- | --- |
| Domain | `InstallPermission` parse and print; `MoveStep::sequence` for both modes |
| Claims | `drive.operator.read` read from `org_permissions[op]` and from top-level `permissions` for a primary `op` org; dropped with another client prefix; never produced by any role |
| Authenticator | Operator only in the operator org: a holder in another org gets none; a non-member holding the permission under a different org key gets none; a disabled config never grants it; missing role claims give 503 |
| Use cases (fakes) | Each operator use case over `FakeOperatorCatalog` / `FakeShardReports`: paging, filters, partial results with a failing and a hanging shard (paused clock), the content-marker test (K14) |
| Postgres | `CatalogAdmin` paged queries and `route_counts`; `ShardAdmin::usage_of`/`audit_states_of` on two shards (`crates/adapters/postgres/tests`) |
| HTTP | Routes mounted only when enabled (404 otherwise); 401, 403 `insufficient_scope`, 403 `forbidden` with an `authz.denied` event, 503 when undetermined, 200; cache and rate limit; the schema allowlist test (K14); OpenAPI snapshot |
| Authz matrix | `authz_matrix.rs` gains an operator table: admin, member and guest of a tenant, a tenant admin holding `drive.operator.read` in their own org, and the operator. Only the operator gets 200; the others 403; with the switch off every role gets 404. The table runs over the fakes in `cargo test` and against live Pyloros in `pyloros.yml` (`tests/pyloros/authz_matrix.py` defines the permission and grants it in an operator org) |
| CLI | The existing `admin shard list` and `tenant list|show` tests pass unchanged on the new use cases (`move-status` and `report` keep their reads, K13) |
| TUI update | Unit tests per screen module on plain state and messages, including capability gating, refresh scheduling from ticks, backoff, single-flight, typed confirmation |
| TUI replay | `tests/replay_<screen>.rs` per new screen (home, each admin screen, each operator screen, help, toasts, themes × 3 for Home, reduced motion) with styled-frame snapshots; mouse paths through `Pilot::click`; snapshots at 80×24 and 160×48 |
| TUI HTTP | `remote/http/admin.rs` and `operator.rs` against the real `/v1` router over the application fakes, served in process, as phase 4c's search and feed tests do |
| End to end | `tui.yml`'s `smoke` job serves `api,worker` with `operator.enabled = true` and the test issuer's operator org. The smoke test opens Home, Admin → Jobs (requeue a dead job seeded by the test), Operator → Shards and Tenants, and checks the frames' text |
| Budget | `tests/frame_budget.rs` (K19) |

### K22 Admin scope at sign-in

- **CLI.** `rustdrive login --admin` asks for `DEFAULT_SCOPE` plus `rustdrive:admin`.
- **TUI.** The TUI's sign-in page offers the same: `Shift+L` starts a device flow with the admin scope. `--admin` on `rustdrive tui` does it when no session exists.
- **The issued scope rules.** The scope the issuer grants is whatever the token carries. The UI reads it from `/v1/me`, never from what it asked for.
- **Sharing the session.** The CLI and TUI share one stored session (phase 4c), so signing in with `--admin` in either gives both the admin scope.
- **Mobile and remote use.** Nothing changes: the device flow already works over SSH.

## Deviations during implementation

What was built differs from the decisions above in these points. The spec deltas and tasks follow what was built.

| Decision | Planned | Built, and why |
| --- | --- | --- |
| K9 Egress | An `Editor` with one host per line, and a diff before saving | A staged table: `a` adds a host (checked inline), `x` removes or restores one, the table marks the difference with the stored list, and `w` shows the diff again before saving on `y`. Each host is validated as it is added, and the review is the same diff |
| K9 Hooks | The test payload in a JSON `Editor` (`EditorSyntax::Json`) | A single-line body field in the test form, parsed as JSON on submit when the sample's MIME type is JSON; an invalid body keeps the form open with the parser's message |
| K11.8 | `AppState.operator: Option<Arc<OperatorServices>>` | `router_with_operator(..., Option<Arc<OperatorServices>>)` mounts the operator routes only with `Some`, and passes the services as an `axum::Extension` layered on those routes alone; `AppState` has no operator field. `RequireOperator` reads the extension first and answers 404 without it, then checks the scope and the install permission. A tenant route cannot reach the services through its state |
| K11.9 | The log line names the operator organization | It does not: `RequestContext` does not carry it, and it is one constant of the node's configuration, the same on every line |
| K13 / A.10 | Every `rustdrive admin` operator read on the use cases | `shard list` and `tenant list\|show` use them. `tenant move-status` stays on `TenantMoves::status`: it prints the raw verification and the full move record, which K14 filters out of the use cases on purpose. `report usage\|jobs\|audit` stay on `ShardAdmin` (now the `ShardReports` implementation) through `tenancy::reports::fan_out`, so their output stays byte for byte the same |
| K8 | "A member sees no Admin" (task B.3) | The Admin section shows for any caller who can use at least one of its screens. Access keys needs only `rustdrive:read`, and Webhooks and Sites need their own permissions, so a member sees Admin with those screens and none of the admin-grant ones. `docs/tui.md` says so |
| K5 Home | Jobs and Install tiles both count jobs | They count different scopes: the Jobs tile reads this organization's queue (`/v1/admin/jobs`), the Install tile the whole install's (`/v1/operator/overview`). The tile is titled "Jobs · this organization" and the Install tile's count reads "dead (install)", so the two cannot be read as disagreeing |

## Risks / Trade-offs

| Risk | Mitigation |
| --- | --- |
| An org admin grants themselves `drive.operator.read` in Pyloros | It counts only in `operator.org_id` (K11.3); a separate type keeps it out of `Permission::ALL` (K11.1); the authz matrix has a row for exactly this case |
| A future DTO field leaks tenant content | The schema allowlist test and the seeded-marker test (K14); security review task |
| Operator fan-out loads the shards | 5 s per-shard timeout, a server-side cache and single-flight per query, a per-subject rate limit, polling only while visible (K7, K12) |
| Node-local gauges confuse behind a load balancer | Labelled as node figures, with version and start time; install-wide figures come from the databases (K13) |
| The operator switch is enabled without an operator org | Startup refuses (K11.5) |
| Termite gaps (no high contrast, no detection of background or reduced motion, single-row table selection) | App-side theme, settings and environment hints, app-side marks (K2, K15, K16) |
| A Termite upgrade breaks snapshots | Pinned tag and commit (D-4c.2); Termite types only in `runtime.rs` and views; snapshots updated in the upgrade PR |
| Container images grow | Measured in the PR; the TUI reads no server config; no new attack surface on servers (K20) |
| Sixel or Kitty output garbles some terminals | `--images off|cells`; cells under tmux and screen by detection (K17) |
| Animations cost CPU over SSH | 33 ms ticks only while a transition runs; reduced motion; nothing loops but the busy indicator (K4, K16) |
| Mutating admin actions by accident | Typed confirmation for shreds, `y` modal for the rest, no automatic retries of writes (K10) |
| Existing TUI users relearn keys (`2` was the queue) | The palette and help overlay list every action; the docs table is regenerated; `--start files` |
| Phase 4/8/9 risk register: Termite young and a git dependency (phase 4), cross-shard reports partial (phase 8) | Unchanged pin policy; `shardsFailed` everywhere a fan-out answers |

## Migration Plan

1. Stream A lands the operator API behind `operator.enabled = false`. Nothing changes for existing installs.
2. Stream B lands the shell and the feature removal together. Old keys keep working where they do not collide, and the docs table changes in the same PR.
3. Streams C and D land screens one PR per group. Each is usable on its own.
4. **Rollback.** Revert the TUI PRs (client-only). The operator API is off unless configured; turning `operator.enabled` off removes it at the next restart.

## Resolved Questions

The owner accepted the proposed answers on 2026-12-12:

1. **No `operator.subjects` allowlist.** The operator organization plus the explicit permission is the model. An allowlist can be added later as a second factor.
2. **No tenant `GET /v1/usage` in this change.** Home ships without a tenant storage gauge; the endpoint is a follow-up change.
3. **Operator reads are logged and counted** (K11.9), not written to an audit chain.
4. **Who gets `rustdrive:admin`.** Stream A checks whether Pyloros's device-flow client grants the scope to any user who asks, and `docs/pyloros.md` says how to restrict it. The UI reads the issued scopes either way (K22).
5. **Stale `openspec/config.yaml` lines** on the TUI and CLI dependencies are fixed in this change (task E.5).
6. **No live replication lag** in the move detail. It is a follow-up change.
