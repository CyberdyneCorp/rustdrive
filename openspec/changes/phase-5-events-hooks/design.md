# Design

## Context

Phase 1 delivered the `events` table (written in the same transaction as every state change, D9), the cursor-paged change feed, the Postgres job queue (D6) and the upload pipeline (stage → commit transaction → jobs). Phase 2 delivered ReBAC checks through `AuthzPort`. This phase adds three consumers of the event stream (SSE, webhooks, post-commit hooks) and one new step in the upload pipeline (pre-commit hooks). Reference: [docs/architecture.md](../../../docs/architecture.md) sections "Events" and "WebAssembly upload hooks".

## Goals / Non-Goals

**Goals:**
- Push events live to clients on any node without new infrastructure.
- Deliver signed webhooks at-least-once, with no SSRF path into the cluster.
- Run tenant WebAssembly on uploads with hard isolation, so a hostile or buggy component cannot affect other tenants or the API.

**Non-Goals:**
- WebSocket transport, NATS, multi-region fan-out.
- Hooks on non-upload triggers; user-installed hooks.
- Exactly-once webhook delivery (receivers deduplicate on `webhook-id`).

## Decisions

### Event fan-out: Postgres LISTEN/NOTIFY wake-ups, events read from the table (D6, D9)
After commit, the outbox trigger issues `NOTIFY rustdrive_events, '<tenant>:<seq>'`. Every API node holds one listening connection. A notification only wakes subscribers; they then read `events` after their cursor. This means a missed notification only delays delivery and never loses an event. A 5 s poll is the fallback. Ports: `EventBus` (subscribe/wake), `EventRepo` (read after cursor). Adapter: `adapters/postgres`. Alternative considered: NATS JetStream — deferred to the backlog, since it adds infra for no v1 need.

### SSE handler shares the change-feed query path (D1)
`/v1/changes/watch` reuses the change-feed use case (`ListChanges`) with the same authz filter. Authorization is checked per event at send time with `AuthzPort::check_bulk`, batched per wake-up, using the short-TTL decision cache from phase 2. The cursor is the SSE `id`. The keep-alive comment is sent every 20 s, under the 25 s requirement.

### Webhook delivery as job kind `webhook.deliver` (D6)
A dispatcher (singleton per tenant via advisory lock) reads events after its cursor, matches subscriptions, and enqueues one `webhook.deliver` job per (subscription, event) with a deterministic `webhook-id = sha256(sub_id ‖ event_seq)`. Workers claim jobs with `SKIP LOCKED`. The backoff schedule is 30 s, 2 m, 10 m, 30 m, 1 h, then hourly to 24 h. Ports: `WebhookRepo`, `JobQueue`, `EgressClient`, `AuthzPort`, `SecretSealer` (`Kms`).

### One egress client for webhooks and hook `http-fetch`
A single `EgressClient` port with an adapter that: rejects non-HTTPS URLs; resolves DNS itself; rejects loopback, RFC 1918, CGNAT, link-local, ULA, `0.0.0.0/8`, multicast and cloud metadata addresses (169.254.169.254, fd00:ec2::254); connects to the checked IP with SNI set to the host; disables redirects; applies a 10 s timeout and a 1 MiB body cap; and enforces the tenant allowlist. Hooks reach it through the hook worker's host `http-fetch`, which forwards over the worker's control channel, so the sandbox has no socket of its own.

### Hook runtime: separate `hooks` role process, wasmtime component model (D4, D8)
`rustdrive serve --role hooks` starts the `hook-worker` binary, which accepts run requests over a local gRPC/Unix socket (or TCP within the cluster) from API nodes (pre-commit) and workers (post-commit). Each run gets a fresh `Store` with fuel, an epoch deadline (ticker thread, 2 s for pre-commit), a `ResourceLimiter` (64 MiB memory, table limits), no WASI filesystem, no sockets. `read-chunk` streams decrypted bytes from the staged blob through the caller, capped per run. Ports: `HookRunner` (application), implemented by `adapters/hooks-wasmtime` (client side) and the `hook-worker` host. Compiled components are cached by SHA-256 on the worker.

### Pre-commit placement in the upload pipeline
The upload use case runs between "staging complete" and "commit transaction". The verdict and any metadata or labels from accepting hooks are carried into the commit transaction, so they become visible atomically with the version. On reject, the staged object is deleted and nothing is written except the `hook_runs` row and a `hook.failed` event (written in its own transaction). Fail-closed is the default; `fail_open` is a per-binding flag for admins.

### Metadata namespace ownership
Each binding's component writes only to `hook.<component-name>`. The host enforces this in `set-metadata`, so the namespace check never depends on the component.

### Web: ChangeFeed service gains SSE mode (D11)
`ChangeFeed` uses a fetch-based SSE reader (EventSource cannot send `Authorization`). View models subscribe through an injected `ChangeFeed` interface. New view models: `WebhooksVM`, `WebhookDeliveriesVM`, `HooksAdminVM`, `HookBindingVM`, all unit-tested with fake services.

### Decisions taken before wave 1 (C1–C25)

Phases 1–4 shipped code the decisions above did not assume: the post-commit `NOTIFY` of decision B4 (one bus per caller today), a pre-commit hook point inside the commit transaction after the events are appended, `AuthzPort::readable_nodes` instead of `check_bulk`, static singleton names, one global job backoff, `HookName` without `-`, the phase-2 404 rule for unreadable nodes, 4a's `RoleDirectory`, and a single role-based binary. The decisions in [streams.md](streams.md) section 0 settle the differences; every stream treats them as fixed, and where they refine a decision above, they win. In short:

| # | Decision |
| --- | --- |
| C1 | Migrations 0800–0899; 0800–0819 create every phase-5 table (`tenant_id`-keyed); streams use reserved sub-ranges |
| C2 | Task 1.1 shares one `PgEventBus` per process; the post-commit `NOTIFY` (B4) already exists |
| C3–C4 | `/v1/changes/watch` reuses `list_changes` (new `kinds` filter) and the feed's signed cursors; a per-node `WatchHub` caps streams per principal and reaches the route through an axum layer; streams close after `changes.watch_max_seconds` |
| C5–C6 | `EgressClient` in `crates/adapters/egress`: HTTPS only, resolve then pin, blocked ranges incl. IPv4-mapped and NAT64, no redirects, 10 s, 1 MiB; the tenant allowlist lives in `tenant_egress` |
| C7 | Permissions `drive.webhooks.manage` and `drive.admin.hooks`; admins hold both by default |
| C8–C11 | Secrets sealed under the tenant KEK; one cluster-wide dispatcher with an idempotent delivery insert; one job per attempt on the webhook schedule; owner context through `RoleDirectory`; auto-disable shown as subscription status; replay by generation |
| C12–C13 | New hidden, audited lifecycle events; `hook.completed` and `hook.failed` are `Readers` kinds; error codes `hook_rejected` (422), `egress_blocked`, `invalid_component` |
| C14–C16 | The `hooks` role of the one binary, holding no database or key access, reached over a length-delimited JSON protocol (one connection per run); it also validates components; wasmtime limits and a WASI subset without filesystem or sockets; `HookRunner` reworked to `validate` and `run` with a caller-side host |
| C17–C18 | Pre-commit hooks run before the commit transaction on every upload path, file-request uploads included; accepted writes are committed with the version; post-commit is the `hook.post_commit` job |
| C19–C20 | Lifecycle REST with component bytes in `hook_components`; hook names use `_`; retention singletons for delivery records and hook runs |
| C21–C25 | `NotWired` accessor defaults until task 7.4; configuration in `config/{hooks,webhooks,egress}.rs`; the web `ChangeFeed` gains SSE behind `ChangeSource`; other clients keep polling; `hooks.yml` and `ssrf.yml` workflows |

## Risks / Trade-offs

| Risk (register) | Mitigation in this change |
| --- | --- |
| WASM hook escape or resource abuse | Separate hook-worker process; fuel + epoch deadline + memory limiter; no WASI FS; network only via egress proxy with allowlist; admin-only install (`hooks.manage`); audited lifecycle; fuzzed host functions; tests for each limit |
| Webhook SSRF and data leakage | HTTPS only; IP checks after DNS resolution and connect to the checked IP (rebinding-safe); no redirects; tenant allowlist; authz re-check before each delivery; payloads carry IDs and changed fields, not content; SSRF test suite in CI |
| Pre-commit hooks add upload latency | 2 s budget per hook, run only when filters match; p95 hook overhead tracked as a metric |
| SSE connections hold API node resources | Per-principal stream cap, idle keep-alive, connections count in node metrics; horizontal scale covered in phase 7 |
| NOTIFY payload loss under load | Notifications are only wake-ups; the source of truth is the `events` table plus a 5 s poll fallback |
| Fail-closed hooks block uploads during a hook bug | Test endpoint before enabling; rollback by rebinding; optional fail-open per binding |
