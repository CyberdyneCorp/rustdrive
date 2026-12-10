# Tasks

## 1. Event fan-out and SSE stream

- [x] 1.1 Share one `PgEventBus` (the post-commit `NOTIFY` of decision B4) per process, so each node holds one listening connection; verify with an integration test that a commit on one connection wakes a listener on another within 1 s and that the process opens one listener connection
- [x] 1.2 Implement `GET /v1/changes/watch` on the `ListChanges` use case with `Last-Event-ID`/`cursor` resume, `drive` and `kinds` filters and `410` for expired cursors; verify with tests for resume-without-gaps, kind filter and expired cursor
- [x] 1.3 Add per-event authz filtering at send time via `AuthzPort::readable_nodes` and the decision cache; verify that a revoked user stops receiving events for that folder and never receives events for unreadable nodes
- [x] 1.4 Add 20 s keep-alives and the per-principal stream cap with `429` + `Retry-After`; verify with tests for idle streams and the cap
- [x] 1.5 Add a two-node compose test showing a client on node A receives an event committed on node B within 2 s
  - Also assert there that a served node holds a single `LISTEN` backend for all its callers (W2-SSE proves it per part only: the registry hands out one bus per database, and one `PgEventBus` opens one listener)
- [x] 1.6 Document `/v1/changes/watch` in the OpenAPI spec and `docs/api/changes.md`; verify the OpenAPI CI check passes

## 2. Egress client

- [x] 2.1 Implement the `EgressClient` port and adapter (HTTPS only, resolve-then-connect to the checked IP, blocked ranges, no redirects, 10 s timeout, 1 MiB cap, tenant allowlist); verify with unit tests for each blocked range, IPv4-mapped IPv6 and a DNS-rebinding test double
- [x] 2.2 Add the tenant egress allowlist setting (admin API + table column); verify a host outside the allowlist is blocked and the setting change is audited
- [x] 2.3 Document the egress rules in `docs/security/egress.md`

## 3. Webhooks

- [x] 3.1 Add `webhook_subscriptions` and `webhook_deliveries` migrations and repos; verify with sqlx tests
- [x] 3.2 Implement the subscription CRUD use cases and `/v1/webhooks` endpoints with `webhooks.manage`, filter-folder read checks, a one-time secret sealed via `Kms`, and URL validation at creation; verify with tests for 201, 403 (no permission), 404 (unreadable folder) and 422 (private URL)
- [x] 3.3 Implement the per-tenant dispatcher (advisory-lock singleton) that matches events to subscriptions and enqueues `webhook.deliver` jobs with a deterministic `webhook-id`; verify each matching event yields exactly one job per subscription, including after a dispatcher restart
- [x] 3.4 Implement the delivery job: authz re-check, Standard Webhooks signing, backoff schedule, `skipped_unauthorized` and `blocked_egress` outcomes, auto-disable after 24 h with an owner event; verify against the Standard Webhooks reference verifier and with tests for retries, same `webhook-id` and auto-disable (clock injected)
- [x] 3.5 Implement `GET /v1/webhooks/{id}/deliveries` and `POST /v1/webhooks/{id}/replay?from=`; verify replay re-delivers after cursor C, and a non-owner gets 404
- [x] 3.6 Write audit entries for create/update/disable/delete/replay; verify with audit log assertions
- [x] 3.7 Add the SSRF test suite (private IPs, metadata IPs, rebinding, redirects, non-HTTPS, oversized responses) as a CI job; verify it passes
- [x] 3.8 Document webhooks, signature verification and retry behavior in `docs/api/webhooks.md` with a receiver example; verify the example verifies a captured delivery
- [x] 3.9 Add the `webhooks.retention` singleton deleting deliveries and attempts older than the event retention window; verify old records are deleted and recent ones kept

## 4. Hook runtime and WIT

- [x] 4.1 Add `wit/rustdrive-hooks.wit` (`rustdrive:hooks@0.1`) and a component validation function that checks the world and version; verify valid and invalid fixtures
- [x] 4.2 Build the `hook-worker` process (`serve --role hooks`) with a per-run store: fuel, epoch deadline ticker, 64 MiB limiter, no WASI FS, no sockets, compiled-component cache by SHA-256; verify with tests for fuel exhaustion, timeout, memory limit and trap
- [x] 4.3 Implement host functions (`read-chunk` with byte cap, `get/set-metadata` restricted to own namespace, `add-label`, `add-annotation`, `http-fetch` via `EgressClient`, `log`); verify each with component fixtures, including a write to a foreign namespace and a blocked metadata-IP fetch
- [x] 4.4 Implement the `HookRunner` client adapter used by API and worker roles; verify that a hook-worker crash returns `crashed` to the caller and API requests keep succeeding
- Moved to `verification-backlog` 3.1: 4.5 Fuzz host-function argument decoding (cargo-fuzz, 10 min in nightly CI); verify no panics
- [x] 4.6 Build `examples/hooks/{reject-executables,exif-extractor,pdf-text}` in CI; verify each runs in the test harness
- [x] 4.7 Document the WIT world, limits and a hook-authoring guide in `docs/hooks.md`; verify the guide's example builds

## 5. Hook lifecycle and upload pipeline

- [x] 5.1 Add `hook_components`, `hook_bindings`, `hook_runs` migrations and repos; verify with sqlx tests
- [x] 5.2 Implement `POST/GET /v1/hooks`, `POST /v1/hooks/{id}/test`, `/v1/hook-bindings` CRUD and `GET /v1/hooks/{id}/runs` with `hooks.manage`; verify a 403 without the permission, a dry run that writes nothing, and rollback by rebinding
- [x] 5.3 Insert the pre-commit step into the upload use case (filter match, priority order, 2 s budget, fail-closed default, `fail_open` flag, accepted metadata/labels committed atomically, staged blob discarded on reject); verify that a hook blocks a commit (422, no listing entry, no `file.created`, a `hook.failed` event and a `rejected` run)
- [x] 5.4 Add the `hook.post_commit` job kind with retries, writing metadata, labels and annotations, and `hook.completed`/`hook.failed` events; verify EXIF metadata appears after a JPEG upload
- [x] 5.5 Write audit entries for upload/bind/enable/disable/rebind; verify with audit log assertions
- [x] 5.6 Add metrics: hook runs by outcome, p95 duration, fuel used; verify they are exported on `/metrics`
- [x] 5.7 Document hook administration in `docs/admin/hooks.md`
- [x] 5.8 Run pre-commit hooks on file-request uploads, which commit through their own path; verify a rejected file-request upload leaves no node, version or quarantine entry and returns the reason
- [x] 5.9 Add the `hooks.run_retention` singleton deleting hook runs older than `hooks.run_retention_days`; verify old runs are deleted and recent ones kept

## 6. Web app

- [x] 6.1 Add the SSE mode to the `ChangeFeed` service (fetch-based reader, Authorization header, cursor resume, 410 → reload); verify with Vitest against a fake stream
- [x] 6.2 Switch every `ChangeSource` subscriber (`DriveBrowserVM` and the other view models already on `ChangeFeed`) to the SSE mode; verify with view-model tests that a rename event updates the listing
- [x] 6.3 Add `WebhooksVM` and `WebhookDeliveriesVM` with views (create with one-time secret, edit, disable, delete, delivery log, replay); verify with Vitest and Testing Library tests, including the hidden create action without `webhooks.manage`
- [x] 6.4 Add `HooksAdminVM` and `HookBindingVM` with views (upload, test with sample file, bind, enable, rollback, runs); verify with Vitest and a not-authorized route test
- [x] 6.5 Show the hook rejection reason in the upload queue; verify with a view-model test
- [x] 6.6 Regenerate the OpenAPI client and run `svelte-check`; verify CI passes

## 7. Exit gate

- [x] 7.1 Run the end-to-end gate on the compose stack: the `reject-executables` hook blocks an executable upload through REST, S3 and WebDAV; verify all three are rejected with the reason
- [x] 7.2 Verify the SSRF test suite passes in CI
- Moved to `verification-backlog` 1.2: 7.3 Run Playwright flows: create a webhook and see a delivery in the log; upload a hook, test it, bind it and see an upload rejected with its reason; a second browser sees a rename live
- [x] 7.4 Run `openspec validate phase-5-events-hooks --strict`, `cargo clippy -D warnings` and the full test suite; verify they are green
