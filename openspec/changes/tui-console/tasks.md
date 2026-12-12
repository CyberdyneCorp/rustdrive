# Tasks

Decisions K1–K22 are in [design.md](design.md). Every group lands its own tests and docs. Each task's verification is part of it.

## Streams, ownership and dependencies

| Stream | Owns (writes) | Depends on | Can start |
| --- | --- | --- | --- |
| A operator API | `crates/domain/src/access.rs` (`InstallPermission`), `crates/domain/src/shard.rs` (`MoveStep::sequence`), `crates/application/src/{auth,context.rs,metrics.rs,operator/}`, `crates/application/src/ports/{operator_catalog,shard_reports}.rs`, `crates/application/src/fakes/operator*.rs`, `crates/adapters/auth-pyloros/src/claims.rs`, `crates/adapters/postgres/src/{catalog/admin.rs,shard_admin.rs}`, `crates/interfaces/http/src/{routes/operator.rs,routes/me.rs,auth/operator.rs,state.rs,routes/mod.rs}`, `crates/interfaces/http/tests/{authz_matrix.rs,operator_*.rs}`, `crates/api-types/src/{operator.rs,me.rs}`, `crates/client/src/operator.rs`, `crates/bin/rustdrive/src/{config.rs,config/operator.rs,wiring/operator.rs,admin/{shard,tenant,tenant_move,reports}.rs}`, `openapi/rustdrive.json`, `web/src/lib/api/generated/`, `deploy/observability/metrics.yaml`, `deploy/pyloros/`, `tests/pyloros/authz_matrix.py`, `docs/operations.md`, `docs/authz.md`, `docs/pyloros.md`, `docs/ops/operator-api.md` | none | now |
| B TUI shell | `crates/tui/src/{state.rs,msg.rs,update.rs,view.rs,cmd.rs,runtime.rs,keys.rs,app.rs,lib.rs}`, `crates/tui/src/{nav,theme,motion,toast,help,caps}.rs`, `crates/tui/src/screens/{home,mod,palette,login}.rs`, `crates/tui/src/remote/{mod.rs,drive/,feed/}`, `crates/tui/tests/{replay_home,replay_shell,frame_budget,keys_doc}.rs`, `crates/bin/rustdrive/{Cargo.toml,src/main.rs,tests/tui_command.rs}`, `crates/client/src/auth/session.rs`, `crates/cli/src/{args.rs,commands/auth.rs}`, `justfile`, `crates/tui/README.md`, `.github/workflows/tui.yml` | none (Install tile on Home: D's `OperatorRemote`) | now |
| C TUI admin | `crates/tui/src/screens/admin/`, `crates/tui/src/remote/admin/`, `crates/tui/tests/replay_admin_*.rs`, `crates/tui/tests/snapshots/admin_*` | B.1 (route and area traits), B.3 (capabilities) | after B.1 |
| D TUI operator | `crates/tui/src/screens/operator/`, `crates/tui/src/remote/operator/`, `crates/tui/tests/replay_operator_*.rs`, `crates/tui/tests/snapshots/operator_*` | B.1; A.4 (`api-types` operator DTOs) for the HTTP side only; the fake side starts on B.1 | after B.1 |
| E docs, CI, screenshots | `docs/tui.md`, `docs/architecture.md`, `docs/cli.md`, `README.md`, `docs/images/tui-*.png`, `ROADMAP.md`, `openspec/config.yaml` | B, C, D for the final text and screenshots; E.1 can start with B | with B |

- **Ordering.** B.1 is the only blocking task for C and D: it fixes `Route`, `Section`, the area-trait split and `Need`. Merge it first.
- **Shared files.** A and B both touch `crates/client`, but in disjoint files (`operator.rs` vs `auth/session.rs`). C and D never edit `keys.rs` directly: each screen module exports its bindings and B.1's `keys.rs` concatenates them, so parallel PRs do not conflict.

## A. Operator API (read-only)

- [x] A.1 Add `InstallPermission::OperatorRead` (`drive.operator.read`) to the domain, separate from `Permission`, and `MoveStep::sequence(mode)` (K11.1, K12). Verify:
  - parse and print;
  - `Permission::ALL` and `role_permissions(Role::Admin)` do not contain it (a compile-level separation plus a test);
  - the sequences of both modes.
- [x] A.2 Parse install permissions in `ClaimMapper` into `Grants.install`, from `org_permissions` and the top-level `permissions` claim, bare or roles-client prefixed (K11.2). Verify:
  - another client's prefix is dropped;
  - roles never produce it;
  - unknown names are dropped.
- [x] A.3 Add `operator.enabled` (default false), `operator.org_id`, `operator.cache_seconds` (5) and `operator.rate_per_minute` (120) to the config, with a startup refusal when enabled without `org_id`. Pass them to the `Authenticator`, which sets `RequestContext.install_permissions` only for members of the operator organization holding the permission there (K11.3–K11.7). Verify each case of the K21 authenticator row, including:
  - disabled config;
  - another org's claim;
  - non-member;
  - role claims missing (503).
- [x] A.4 Add `crates/api-types/src/operator.rs` (overview, shards, tenants, tenant, moves, move, usage, jobs, `ShardFailed`) and `installPermissions` on `Me` (K12). Verify the serde round-trips and camelCase names.
- [x] A.5 Add the ports `OperatorCatalog` and `ShardReports`, their fakes, and the Postgres implementations on `CatalogAdmin` and `ShardAdmin`: paged placements and moves, `placement_counts`, `route_counts` (counts only), `usage_of`, `audit_states_of` (K13). Verify:
  - paging with ties;
  - filters;
  - `route_counts` never selects `key` (a query-text test);
  - two-shard Postgres tests in `crates/adapters/postgres/tests`.
- [x] A.6 Add the operator use cases in `crates/application/src/operator/` with `OperatorContext` and `OperatorServices`, fan-out at 5 s with `shardsFailed`, and node counters in `application::metrics` (K12, K13). Verify each use case over the fakes:
  - a failing shard and a hanging shard (paused clock);
  - verification and replication JSON reduced to the summary fields;
  - the seeded-marker content test (K14).
- [x] A.7 Add the `RequireOperator` extractor and `/v1/operator/*` routes, mounted only when enabled, with `OperatorServices` as an `axum::Extension` on the operator routes alone (`router_with_operator`; design, "Deviations"); the per-path cache with single-flight; the per-subject rate limit; `installPermissions` in `/v1/me`; logging; and `rustdrive_operator_requests_total` in `deploy/observability/metrics.yaml` (K11.8, K11.9, K7). Verify:
  - 404 when off;
  - 401, 403 `insufficient_scope`, 403 `forbidden` with an `authz.denied` event, 503 when undetermined, 200;
  - 429 with `Retry-After`;
  - one fan-out for two concurrent identical requests;
  - `check_metrics_contract.py`.
- [x] A.8 Regenerate `openapi/rustdrive.json` and `web/src/lib/api/generated/` and add `crates/client/src/operator.rs`. Add the operator table to `crates/interfaces/http/tests/authz_matrix.rs` (K21). Verify:
  - the schema allowlist test fails on an added property;
  - the authz matrix passes over the fakes;
  - `npm run check` in `web/`.
- [ ] A.9 Grant the permission on live Pyloros: define `drive.operator.read` and an `operator` role granting only it in `deploy/pyloros`, and in `tests/pyloros/authz_matrix.py` create a tenant and an operator organization, grant the role to one account in the operator organization and to a tenant admin in their own organization, mint their tokens with `rustdrive:admin`, and run the `authz_matrix.rs` operator table on them through the real `Authenticator`, `PylorosAuth` and `ClaimMapper`. Verify that the `pyloros.yml` matrix step passes, that only the operator gets 200, and that a security review of K11 and K14 is recorded in the PR.
- [x] A.10 Move `rustdrive admin shard list` and `tenant list|show` onto the operator use cases (K13); `tenant move-status` and `report usage|jobs|audit` keep their own reads, because their output carries what K14 keeps out of the use cases (K13, "As built"). Verify that their existing tests in `crates/bin/rustdrive/tests` and the admin unit tests pass with unchanged output.
- [x] A.11 Docs:
  - `docs/operations.md`: `operator.*` rows and the commands table note;
  - `docs/authz.md`: the operator table;
  - `docs/pyloros.md`: defining and granting `drive.operator.read`;
  - new `docs/ops/operator-api.md`: endpoints, auth model, what is never returned, the cache and limits.

  Verify the docs link check.

## B. TUI shell, home and the feature removal

- [x] B.1 Add the route model (`Section`, `Route`, sub-tabs), the area traits `DriveRemote`, `FeedRemote`, `AdminRemote` and `OperatorRemote` with a blanket `Remote`, empty admin and operator modules with their fakes, and per-module binding lists concatenated in `keys.rs` (K1, K6). Verify:
  - existing replay tests pass after moving screens under Files and Activity;
  - `keys_doc.rs` regenerates the table;
  - `--start files` opens the browser.
- [x] B.2 Add `Msg::Tick` from a Termite timer (250 ms idle, 33 ms while animating), refresh scheduling with visibility, single-flight, backoff and `Retry-After`, and `Ctrl+r` (K4, K7). Verify unit tests on ticks and backoff, and that an idle console produces no command and no redraw.
- [x] B.3 Add `Capabilities` from `/v1/me` (roles, permissions, scopes, `installPermissions`, reading the field when present) and `Need` on bindings and screens, with hide or disable rules and reasons (K8). Verify:
  - a member sees Admin only for the screens they may use (Access keys with the read scope; Webhooks and Sites with their permissions), never Jobs, Keys, Groups, Audit or the tenant-admin-role screens;
  - an admin without the scope sees disabled screens with the sign-in hint;
  - a 503 hides nothing.
- [x] B.4 Add the shell views: the tab strip with the animated track, the sidebar (≥ 100 columns), the help overlay `?`, state-held toasts, and mouse input with `--no-mouse` (K1, K3, K17). Verify the replay tests `replay_shell.rs` at 80×24 and 160×48, including clicks.
- [x] B.5 Add `theme.rs` with dark, light and high-contrast stylesheets, `--theme`, `tui.toml`, the `COLORFGBG` hint, `Ctrl+t`, and the AA contrast test; add `motion.rs` with transitions and reduced motion (flag, setting, environment, `TERM`) (K15, K16). Verify Home snapshots in three themes, and a reduced-motion replay with no intermediate frame.
- [x] B.6 Build Home: recent files, throughput from the queue, the activity sparkline, jobs and keys tiles, alerts, and the Install tile on `OperatorRemote` (fake until D.2) (K5). Verify `replay_home.rs` as member, admin and operator, a failing tile, and the alert-to-screen navigation.
- [x] B.7 Move the activity feed to `GET /v1/changes/watch` with `Last-Event-ID`, falling back to the polling follower, retrying the stream after 60 s, and routing events to the sparkline and the open folder (K7). Verify HTTP tests against the in-process router (stream, 429 fallback), and the feed replay tests.
- [x] B.8 Show inline images in the preview (PNG and JPEG ≤ 8 MiB, `--images`, the cell fallback) and add OSC 8 links with `--no-links` (K17). Verify:
  - a preview replay with a cell-mode image snapshot;
  - a >8 MiB image and a ZIP download nothing (fake remote request log).
- [x] B.9 Add `rustdrive login --admin` and the TUI's admin sign-in (`Shift+L`, `rustdrive tui --admin`) (K22). Verify a mock-issuer test that the requested scope includes `rustdrive:admin` only when asked, and the `whoami` output.
- [x] B.10 Remove the `tui` feature: `crates/bin/rustdrive/Cargo.toml`, `main.rs`, `tests/tui_feature.rs` → `tests/tui_command.rs`, `justfile`, `crates/tui/README.md`. Update `.github/workflows/tui.yml`: one release job, the frame-budget test, the `termite-free` job of `tui.yml` deleted, `smoke` kept (K20). Verify:
  - `cargo build --release -p rustdrive` lists `tui` in `--help`;
  - `cli.yml`'s `termite-free` job still passes;
  - `scripts/check_dependency_direction.py` passes.
- [x] B.11 Add `tests/frame_budget.rs`: Home and a 500-row table at 200×60 in at most 8 ms in release, finishing within 1 s in debug; tables capped at 2,000 rows (K19). Verify it runs in `tui.yml`'s release job.

## C. TUI admin screens

Each task: a screen module in `screens/admin/`, its `AdminRemote` methods in `remote/admin/` (fake and HTTP), update unit tests, replay snapshots, and HTTP tests against the in-process `/v1` router over the application fakes (K9).

- [x] C.1 Jobs: state and kind filters, 5 s refresh, requeue with confirmation, error detail. Verify the K9 row, the 403 stop-and-recheck path, and the dead-jobs alert link from Home.
- [x] C.2 Keys: status panel, rotation progress, rotate, and the typed-confirmation shred for tenant and blob (K10). Verify that a mismatch sends nothing, paste is refused, the 60 s timeout cancels, and the typed tenant ID is sent as `confirmTenantId`.
- [x] C.3 Groups and members editor. Verify create, delete, add and remove member, and inline validation errors.
- [x] C.4 Audit: log browser with jump to a sequence, verify with busy indicator and verdict, anchoring panel with links, export to a named local file with progress. Verify a failed-verification snapshot and its Home alert, and an export to a temporary directory.
- [x] C.5 Egress allowlist as a staged table of hosts with a diff review before saving (design, "Deviations"), and webhooks with deliveries, replay, create and edit forms, and the secret shown once. Verify inline validation errors, deliveries paging, and that the secret is absent from state after the dialog closes.
- [x] C.6 Hooks: components, runs, a test whose single-line body is validated as JSON on submit (design, "Deviations"), bindings with fail-open switch, and component upload from a local `.wasm`. Verify a test-run result snapshot and bindings toggling.
- [x] C.7 Credits (read-only), IPFS remote pinning (masked token), bucket aliases (folder picker), access keys (secret once, copy), and sites (links). Verify role gating (tenant admin role vs permission) per screen as in the "Not a tenant admin" scenario.

## D. TUI operator screens

Each task: a screen module in `screens/operator/`, its `OperatorRemote` methods in `remote/operator/` (fake first; HTTP after A.4 and A.7), update tests, replay snapshots, and HTTP tests against the in-process router with the operator API enabled (K12).

- [x] D.1 The demo install in the fake: 3 shards (one draining, one unready), 40 tenants, an online move in `catching_up`, a done fenced move, an aborted move, partial reports with one failed shard (K6). Verify that `rustdrive tui --demo` shows every operator screen.
- [x] D.2 Overview tile set and the Operator → Overview screen, with stale badges and `shardsFailed` cells. Verify snapshots with a failed shard and with stale data after a 503.
- [x] D.3 Shard grid: state, accepts tenants, weight, tenant count, readiness dot and reason. Verify an unready shard snapshot and the 5 s refresh only while visible.
- [x] D.4 Tenants table: paging, shard and state filters, sorting by size, a detail modal with audit state and moves. Verify three-page paging, the filter round-trip, and the detail of a tenant whose shard failed (sizes shown as unavailable).
- [x] D.5 Moves timeline: each move's step sequence with the current step highlighted, timings, fence attempts, abort requested, error; a detail modal with the verification summary. Verify online and fenced sequences and an aborted move.
- [x] D.6 Usage chart (bars per shard, top tenants table) and jobs backlog per shard and kind. Verify the failed-shard bar and that the total excludes it.
- [x] D.7 Hide the Operator section on a 404 from the server ("operator API off") and on missing `installPermissions`. Verify that a tenant admin presses `5` and no operator request is sent (fake remote request log).

## E. Docs, CI and screenshots

- [x] E.1 `docs/tui.md`:
  - the console sections, keys, Home, the admin and operator screens, refresh rules, permissions in the UI, themes, reduced motion, images, links;
  - the build section without the feature;
  - the testing section with the new tests;
  - the regenerated bindings table.

  Verify `keys_doc.rs` and the docs link check.
- [x] E.2 `docs/architecture.md`:
  - a decision-log row for the feature removal (C11 obsolete since V5);
  - the D10 text, the TUI building-blocks table and the risk row;
  - the operator API in the sharding section.

  Update `docs/cli.md` for `login --admin`. Verify the docs link check.
- [ ] E.3 Add `tui.yml`'s smoke job extension: serve `api,worker` with `operator.enabled = true`, the test issuer's operator org and permission, and seed a dead job; the e2e test opens Home, Admin → Jobs (requeue), and Operator → Shards and Tenants (K21). Verify the job is green.
- [x] E.4 Add README screenshots of the console to `docs/images/`: Home dark, Home light, Admin → Jobs, Operator → Moves, high contrast. Capture them from `rustdrive tui --demo` via Termite's SVG snapshot (`Snapshots::svg`), converted to PNG. Add the `ROADMAP.md` note for this change. Verify the README links.
- [x] E.5 Update the stale `openspec/config.yaml` context lines on the TUI and CLI dependencies (resolved question 5). Verify `openspec validate --all --strict`.

## F. Exit gate

- [ ] F.1 `cargo fmt`, `cargo clippy -D warnings`, `cargo test`, `npm run check`, and `openspec validate --all --strict` pass; `ci.yml`, `cli.yml`, `tui.yml` and `pyloros.yml` are green on the merge commit.
- [x] F.2 A security review of the operator API against K11 and K14:
  - the authz matrix rows;
  - the content allowlist and seeded-marker tests;
  - the switch-off 404;
  - the undetermined 503.

  Findings are fixed with regression tests in the same change.
- [x] F.3 Every function added stays within the cognitive-complexity targets in `openspec/config.yaml` (backend 15), measured with the cognitive-complexity skill. Irreducible ones are flagged in the PR.
