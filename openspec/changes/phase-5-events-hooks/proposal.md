# Proposal

Phase 5 · Events & hooks ([ROADMAP.md](../../../ROADMAP.md)). About 3 weeks.

## Why

Phase 1 records every state change as an event, but the only way to read events is to poll the change feed. Integrations need events pushed to them, and tenants need to run their own policy and extraction code on uploads without forking Rustdrive. This phase adds a live event stream, signed outbound webhooks and sandboxed WebAssembly upload hooks.

## What Changes

- Add `GET /v1/changes/watch`: a Server-Sent Events stream of the same authz-filtered events as the change feed, resumable from a cursor.
- Add webhook subscriptions (`/v1/webhooks`) with drive, subtree, kind and mime filters. Deliveries are signed per the Standard Webhooks spec, at-least-once with backoff, auto-disabled after sustained failure, and can be replayed. There is a delivery log.
- Add SSRF protection to every outbound webhook request: HTTPS only, private and metadata IP ranges blocked after DNS resolution, an optional per-tenant egress allowlist, a timeout and a response-size cap.
- Add WebAssembly upload hooks (`rustdrive:hooks@0.1` WIT world): pre-commit hooks can accept or reject a version within a 2 s budget. Post-commit hooks run as background jobs and write metadata, labels and annotations in their own namespace.
- Add the hook lifecycle: upload a component, stage it, test it against a sample file, bind it with a filter and priority, enable, roll back by rebinding. Run history is recorded.
- Run hooks in a separate `hooks` role process with fuel, epoch deadline, memory and read-byte limits. Hooks have no filesystem; their network access goes only through the egress proxy.
- Emit `hook.completed` and `hook.failed` events. Audit hook and webhook changes.
- Web app: webhook management with the delivery log and replay; hooks admin (upload, test, bind, enable, runs); live drive updates switch from polling to the SSE stream.

## Non-goals

- WebSocket transport for the change stream (optional, later).
- NATS JetStream as the event bus; cross-node fan-out stays on Postgres `LISTEN/NOTIFY` (multi-node hardening is phase 7).
- Hook marketplaces, or letting non-admin users install hooks.
- Hooks on events other than upload commit (for example on move or share).
- Server-blind end-to-end folders that would hide plaintext from hooks (backlog).

## Capabilities

### New Capabilities

- `event-streaming`: live push of authz-filtered change events over SSE, with cursor resume and keep-alives.
- `webhooks`: subscription management, signed at-least-once delivery, retries, auto-disable, replay, delivery log and SSRF-safe egress.
- `upload-hooks`: WebAssembly pre-commit and post-commit hooks: component lifecycle, bindings, sandbox limits, host API and run records.
- `web-automation`: web screens for webhooks and upload hooks, and live drive updates driven by the event stream.

### Modified Capabilities

None. Phase 1–4 capabilities are not archived yet; this change only adds capabilities.

## Impact

- New crates and modules: `adapters/hooks-wasmtime`, `hook-worker` binary role, `wit/rustdrive-hooks.wit`, `examples/hooks/{reject-executables,exif-extractor,pdf-text}`. New webhook delivery and egress-proxy modules in the worker role.
- Upload pipeline: a pre-commit step between staging and the commit transaction; a post-commit job kind.
- Tables: `webhook_subscriptions`, `webhook_deliveries`, `hook_components`, `hook_bindings`, `hook_runs`.
- REST: `/v1/changes/watch`, `/v1/webhooks*`, `/v1/hooks*`, `/v1/hook-bindings*`. OpenAPI and the generated web client are regenerated.
- RBAC permissions used: `webhooks.manage`, `hooks.manage`.
- Web: new view models and views under `web/src/lib/{viewmodels,views}`. `ChangeFeed` service gains an SSE mode.
