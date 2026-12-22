# Observability: traces, logs, error reports, metrics, dashboards and alerts

What a Rustdrive node reports and how to wire it into a monitoring stack. The settings are in
[operations](../operations.md#settings) (`observability.*`, `log.*`); the design is
decision S13 (telemetry) and S12 (metrics) of `openspec/changes/phase-7-scale-ops/streams.md`.

| Signal | Where it goes | Default |
| --- | --- | --- |
| Traces | OTLP over HTTP/protobuf to `observability.otlp_endpoint` | off |
| Logs | stderr, one JSON object per line (`log.format = "pretty"` for development) | on |
| Error reports | Sentry at `observability.sentry_dsn` | off |
| Metrics | Prometheus `GET /metrics` on `observability.metrics_addr` | on (loopback) |
| Health | `GET /healthz` and `GET /readyz` | on |

Without a collector endpoint and a DSN a node sends nothing anywhere: telemetry leaves the
process only to the endpoints an operator configures.

## Traces

Set `observability.otlp_endpoint` to a collector's OTLP/HTTP base URL
(`http://otel-collector:4318`); spans are posted to `<endpoint>/v1/traces` in batches, without
proxy environment variables (the collector is operator infrastructure, reached directly). gRPC
is not supported. `service.name` is the role list of the process (`api`, `api,worker`),
`service.namespace` is `observability.service_namespace` and `service.instance.id` the host name
(the pod name on Kubernetes): `HOSTNAME`, else the kernel's host name on Linux
(`/proc/sys/kernel/hostname`, `/etc/hostname`), else `unknown`.

Sampling is parent-based: `observability.trace_sample_ratio` (default `0.1`) of new traces are
kept, and a trace that arrived sampled keeps that decision in every role it crosses. Set the
ratio to `1` while investigating, back to a fraction under load.

### What a trace holds

| Span | Kind | Where | Attributes |
| --- | --- | --- | --- |
| `GET /v1/files` (method and route template) | server | every api request | `request_id`, `method`, `path` (the template), `tenant_id` once authenticated, `status`; a 5xx marks the span as an error |
| `db.commit` | client | every committed transaction | |
| `job <kind>` | consumer | the worker running a job | `job.kind`, `job.id`, `job.attempt`, `tenant_id` |
| `hook.run` | client | the role calling the hooks role | `hook.trigger`, `hook.sha256` |
| `hook.execute` | server | the hooks role running the component | |

A request no route matched (a scanner, a typo) is named `<METHOD> unmatched`, so client text
never names a span. `/healthz`, `/readyz` and `/metrics` create no exported span. Spans never
carry headers, the query string, path parameters (link and file-request tokens), request or
response bodies, or decrypted metadata; span names, attributes, events and error statuses pass
the [redaction](#redaction) before export.

### How a trace crosses roles

1. **HTTP.** A `traceparent` header is accepted only when the peer is one of
   `api.trusted_proxies` (an ingress or load balancer that starts or forwards traces). From any
   other peer it is ignored and the request starts a new trace, so a client can neither join
   the server's traces nor choose their IDs. Only `traceparent` is read; `tracestate` and
   baggage are ignored.

   **A trusted proxy must not pass a client's `traceparent` through.** Most ingresses forward
   request headers unchanged, and the node believes whatever its trusted proxy sends: a client
   could then join the server's traces, and, because sampling follows the parent, force every
   one of its requests to be sampled (`-01`), defeating `trace_sample_ratio` and flooding the
   collector. Configure each proxy in `api.trusted_proxies` to either start the trace itself
   (overwriting `traceparent`) or drop the client's `traceparent` and `tracestate`. With nginx,
   without tracing in the proxy:

   ```nginx
   location / {
       proxy_set_header traceparent "";   # an empty value is not sent upstream
       proxy_set_header tracestate "";
       proxy_pass http://rustdrive-api;
   }
   ```

   With the nginx OpenTelemetry module (`otel_trace on; otel_trace_context inject;`) or an
   ingress controller's tracing enabled (ingress-nginx `enable-opentelemetry: "true"`), the
   proxy replaces the header with its own span's context, which is what you want. Without
   trusted proxies (the default) no `traceparent` is ever believed.
2. **Jobs.** When a use case enqueues a job inside a request (an upload's `hook.post_commit`,
   say), the queue stores the request span's `traceparent` in
   `jobs.traceparent` (migration 1030). The worker that runs the job continues that trace, on
   whichever node it runs and however late. Jobs enqueued outside a trace (singletons, older
   nodes) start their own.
3. **Hooks.** The `Run` frame of the hooks protocol carries the caller's `hook.run` context in
   an optional `traceparent` field; the hooks role's `hook.execute` span is its child. Callers
   and hooks roles of different versions interoperate: the field is optional both ways.

So one upload with a post-commit hook is one trace: the request, its commit, the
`hook.post_commit` job and the hook run on the hooks role
(`crates/bin/rustdrive/tests/telemetry_trace.rs` checks it against an in-test collector).

**Webhook deliveries carry no trace header**, whatever the sampling: a receiver belongs to a
tenant and must not learn internal trace IDs. Nothing injects trace context into outbound
requests (webhooks, hook `http-fetch`, pinning, Arweave).

## Logs

Each line is one JSON object:

```json
{"timestamp":"2026-12-09T13:27:00.651758Z","level":"ERROR","target":"rustdrive_http::error",
 "role":"api","node":"rustdrive-api-7c9f-x2","span":"request","request_id":"9b2f6c1e-...",
 "method":"POST","path":"/v1/files","tenant_id":"0193...","code":"internal",
 "message":"request failed","trace_id":"0af7651916cd43dd8448eb211c80319c",
 "span_id":"b7ad6b7169203331"}
```

- `node` identifies the process and `role` the role at work: the process's role list
  (`api,worker`), narrowed to one role (`worker`) for lines written inside that role's task.
  The fields of every enclosing span (`request_id`, `tenant_id`, `job.kind`, ...) are merged in,
  and `span` names the innermost one; none of them can overwrite `timestamp`, `level`,
  `target`, `node`, `trace_id` or `span_id`.
- `trace_id` and `span_id` are present whenever the line was written inside a trace, **also
  when no collector is configured**: they match the trace (when exported) and the Sentry report
  of the same failure. Search the logs by `trace_id` to follow a request into its jobs and hook
  runs on other nodes.
- `log.level` (or `RUST_LOG`) filters; rmcp's `debug` and `trace` events are always dropped.

## Error reports (Sentry)

With `observability.sentry_dsn` (a secret: set it through `RUSTDRIVE_OBSERVABILITY__SENTRY_DSN`
or `observability.sentry_dsn_file`) every `error` log event and every panic becomes a Sentry
event. Each carries the tags `trace_id` and `span_id` and the trace context of the request or
job it happened in, the release (the crate version) and the node as `server_name`. A failed
request is reported once, by the error mapper, with its cause.

Before an event is sent, `send_default_pii` is off and the event's request (body, headers,
cookies, query string), user and breadcrumbs are dropped; its message, exception values, tags,
extra data and field contexts pass the redaction below. Without a DSN the client is never
started and nothing is sent.

## Redaction

One deny list applies to log fields, exported span attributes and events, and Sentry events
(`crates/bin/rustdrive/src/telemetry/redact.rs`):

- A field whose name contains a segment `authorization`, `cookie`, `secret`, `token`,
  `password`, `passphrase`, `credential`, `dek`, `key`, `signature`, `presigned` or `dsn` (or
  its plural) is recorded as `[redacted]`, whatever its value: `authorization`,
  `link_password`, `wrapped_dek`, `object_key`, `sentry_dsn`.
- In any other text (including span names and error statuses), the word after `Bearer` or
  `Basic`, the value after `signature=`, `X-Amz-Signature=` or `X-Amz-Credential=` (presigned
  URLs), a JSON Web Token and an S3 secret access key or app password (40 or 32 upper-case
  base32 characters) are replaced by `[redacted]`.

Request bodies and file content are never recorded. The HTTP end-to-end suite
(`scripts/smoke/run.sh`, the CI `smoke` job) runs with every span exported to a local collector
and debug logs, then `scripts/scan_telemetry.py scan` searches the server log and the raw span
exports for the suite's bearer tokens, signing key, master key, S3 secret, link password and
fixture plaintext, for every share-link token, file-request token, S3 secret and app password
the server handed out during the run (`scripts/smoke/recording-curl.sh` records them), and for
anything shaped like a token or a credential secret. A finding fails the job and names the file
and offset, never the value; so does a missing capture (no span exported). To run the scan on
your own captures:

```sh
python3 scripts/scan_telemetry.py receive --port 4318 --out /tmp/spans &   # a collector stand-in
python3 scripts/scan_telemetry.py scan --needle "$TOKEN" server.log /tmp/spans
```

## Metrics

Every role serves `GET /metrics` on `observability.metrics_addr` (default `127.0.0.1:9464`, a
listener of its own; expose it only to the monitoring network). The authoritative list is the
metrics contract [`deploy/observability/metrics.yaml`](../../deploy/observability/metrics.yaml);
dashboards and alerts may name only metrics listed there (`scripts/check_metrics_contract.py`).

| Metric | Type | Labels | Roles |
| --- | --- | --- | --- |
| `rustdrive_http_requests_total` | counter | `role`, `route`, `method`, `status_class` | api, s3, dav, mcp, sites |
| `rustdrive_http_request_duration_seconds` | histogram | `role`, `route`, `method` | api, s3, dav, mcp, sites |
| `rustdrive_upload_bytes_total` | counter | `interface` | api, s3, dav, mcp |
| `rustdrive_download_bytes_total` | counter | `interface` | api, s3, dav, mcp, sites |
| `rustdrive_jobs_ready` | gauge | `kind` | worker |
| `rustdrive_jobs_oldest_ready_seconds` | gauge | `kind` | worker |
| `rustdrive_jobs_running` | gauge | `kind` | worker |
| `rustdrive_jobs_dead` | gauge | `kind` | worker |
| `rustdrive_jobs_finished_total` | counter | `kind`, `outcome` | worker |
| `rustdrive_authz_check_duration_seconds` | histogram | `backend` | api, s3, dav, mcp |
| `rustdrive_authz_cache_requests_total` | counter | `result` | api, s3, dav, mcp |
| `rustdrive_operator_requests_total` | counter | `endpoint`, `outcome` | api with `operator.enabled` (tui-console) |
| `rustdrive_sse_streams` | gauge | | api |
| `rustdrive_webhook_deliveries_total` | counter | `outcome` | worker |
| `rustdrive_webhook_auto_disabled_total` | counter | | worker |
| `rustdrive_hook_runs_total` | counter | `trigger`, `outcome` | roles with `hooks.endpoint` |
| `rustdrive_hook_run_duration_seconds` | summary | `trigger` | roles with `hooks.endpoint` |
| `rustdrive_hook_fuel_consumed_total` | counter | `trigger` | roles with `hooks.endpoint` |
| `rustdrive_hook_unavailable_total` | counter | `trigger` | roles with `hooks.endpoint` |
| `rustdrive_singleton_held` | gauge | `task` | worker |
| `rustdrive_gc_candidates` | gauge | | worker |
| `rustdrive_gc_deleted_total` | counter | | worker |
| `rustdrive_gc_reclaimed_bytes_total` | counter | | worker |
| `rustdrive_gc_revived_total` | counter | | worker |
| `rustdrive_gc_held_total` | counter | `source` | worker |
| `rustdrive_gc_orphans_deleted_total` | counter | | worker |
| `rustdrive_gc_missing_objects` | gauge | | worker |
| `rustdrive_gc_dry_run_bytes` | gauge | | worker |
| `rustdrive_quota_refusals_total` | counter | `interface`, `scope` | api, s3, dav, mcp (after a quota refusal; `share` counts file-request uploads, served by api) |
| `rustdrive_quota_plan_sync_failures_total` | counter | `reason` | worker |
| `rustdrive_quota_plan_sync_age_seconds` | gauge | | worker |
| `rustdrive_quota_unknown_plan_tenants` | gauge | | worker |
| `rustdrive_usage_drift_bytes` | histogram | `scope` | worker (after a correction) |
| `rustdrive_usage_corrections_total` | counter | `scope` | worker |
| `rustdrive_usage_reconcile_seconds` | histogram | | worker (after a reconcile) |
| `rustdrive_retention_refusals_total` | counter | `path` | api, s3, dav, mcp, worker (a deletion of preserved content was refused) |
| `rustdrive_versions_pruned_total` | counter | | worker |
| `rustdrive_legal_holds_active` | gauge | `shard` | worker |
| `rustdrive_retention_paused` | gauge | `shard` | worker |
| `rustdrive_retention_clock_skew_seconds` | gauge | `shard` | worker |
| `rustdrive_thumbnails_made_total` | counter | `outcome` | worker |
| `rustdrive_thumbnail_duration_seconds` | histogram | | worker (after a decode) |
| `rustdrive_thumbnail_requests_total` | counter | `result` | api |
| `rustdrive_ai_requests_total` | counter | `operation`, `outcome` | worker |
| `rustdrive_ai_request_duration_seconds` | histogram | `operation` | worker (after a request to the model gateway) |
| `rustdrive_ai_tokens_total` | counter | `operation`, `direction` | worker |
| `rustdrive_ai_waiting` | gauge | | worker (the holder of `ai.sweep`; 0 elsewhere) |
| `rustdrive_ai_gateway_up` | gauge | | worker with `ai.enabled` |
| `rustdrive_db_pool_connections` | gauge | `pool`, `state`, `shard` | api, s3, dav, mcp, worker |
| `rustdrive_ready` | gauge | `dependency` | every role |
| `rustdrive_audit_verify_failures_total` | counter | `reason` | worker |
| `rustdrive_replica_reads_total` | counter | `target` | api with `database.replica_url` |
| `rustdrive_shard_ready` | gauge | `shard` | every role with a database (phase 8) |
| `rustdrive_catalog_ready` | gauge | | every role with a database (phase 8) |
| `rustdrive_routing_cache_requests_total` | counter | `result` | every role with a database (phase 8) |
| `rustdrive_routing_retries_total` | counter | | every role with a database (phase 8) |
| `rustdrive_tenant_moves` | gauge | `state` | worker (phase 8; online steps phase 9) |
| `rustdrive_tenant_move_step_seconds` | histogram | `step`, `mode` | worker (phase 8; `mode` phase 9) |
| `rustdrive_tenant_fenced_seconds` | histogram | `mode` | worker (phase 8; `mode` and buckets from 0.1 s phase 9) |
| `rustdrive_tenant_move_replication_lag_bytes` | gauge | `shard` | worker running an online move (phase 9) |
| `rustdrive_tenant_move_replication_lag_seconds` | gauge | `shard` | worker running an online move (phase 9) |
| `rustdrive_tenant_move_retained_wal_bytes` | gauge | `shard` | worker running an online move (phase 9) |
| `rustdrive_tenant_move_sync_tables` | gauge | `state` | worker running an online move (phase 9) |
| `rustdrive_tenant_move_apply_errors_total` | counter | `shard`, `kind` | worker running an online move (phase 9) |
| `rustdrive_tenant_move_fence_attempts_total` | counter | `result` | worker running an online move (phase 9) |
| `rustdrive_tenant_move_post_verify_total` | counter | `result` | worker that ran an online move's verification after cut-over (phase 9) |
| `rustdrive_tenant_move_orphaned_objects` | gauge | `shard`, `kind` | worker running `moves.replication_janitor` (phase 9) |

Throughput counters count plaintext bytes through the encrypting and decrypting streams of the
node that served the transfer, by `interface` (`api`, `share`, `s3`, `dav`, `mcp`, `sites`). Queue
gauges describe the whole cluster (every worker reports them; dashboards take the max), while
`_total` counters are per node. `route` is always a route template, never a raw path.

With shards (phase 8, decision T22) the database-backed series gain a `shard` label as their
owner streams land: pools, replica reads, the job gauges and counters, `rustdrive_singleton_held`
and `rustdrive_ready`. Queue gauges then describe one shard's queue, and each shard elects its own
singleton holders, so dashboards and rules aggregate by `shard` as well (a series without the
label, from a single-database node, counts as one shard). No metric carries a tenant label;
`scripts/check_metrics_contract.py` refuses one.

## Dashboards

Grafana dashboards (JSON, Prometheus data source) are in
[`deploy/dashboards/`](../../deploy/dashboards); provision the directory or import each file.

| File | Title | Shows |
| --- | --- | --- |
| `api.json` | Rustdrive / API | Requests by role and status, 5xx ratio, top routes, requests by node, folder listing p50/p99 against the 150 ms target, p99 by route, SSE streams, database pools, readiness |
| `workers.json` | Rustdrive / Workers | Singleton holders per task, webhook deliveries and auto-disables, hook runs, durations, fuel and unavailability, audit verify failures, thumbnail decodes by outcome and duration, thumbnail requests by answer, model gateway requests by outcome and duration, files waiting for it, tokens |
| `storage.json` | Rustdrive / Storage throughput | Download and upload throughput by interface and by node, 24 h volume |
| `authz.json` | Rustdrive / Authorization | Backend check duration and rate, decision-cache hit ratio, replica reads |
| `jobs.json` | Rustdrive / Job queue | Ready, oldest ready and running jobs by kind, finished jobs by outcome, dead letters |
| `gc.json` | Rustdrive / Blob GC | Candidates, reclaimed and dry-run bytes, deletions and revivals, holds by source, orphans and missing objects |
| `quotas.json` | Rustdrive / Quotas | Oldest plan sync, unknown plans, sync failures by reason, reconcile corrections, drift and duration, quota refusals |
| `retention.json` | Rustdrive / Retention | Pause and clock skew of automatic deletion, active legal holds, pruned versions, refused deletions by path |
| `shards.json` | Rustdrive / Shards | Shard and catalog readiness, pools, ready jobs, replica reads and unheld singletons per shard, routing-cache results and retries, tenant moves by step, step durations and fenced time |
| `online-moves.json` | Rustdrive / Online moves | Online tenant moves: moves by step, tables by sync state, replication lag, retained WAL and apply errors per source shard, orphaned replication objects, online fence duration and attempts, step durations, post-cut-over verification |

The API, workers, authorization, job-queue and retention dashboards, the shards dashboard and
the online-moves dashboard have a `shard`
variable (multi-valued; All also matches series without the label).

## Alerts

Prometheus rules are in [`deploy/alerts/rules.yaml`](../../deploy/alerts/rules.yaml), tested with
`promtool test rules` (`deploy/alerts/tests/`). `severity` is `critical` (page) or `warning`.

| Alert | Fires when | Severity | First look |
| --- | --- | --- | --- |
| `RustdriveListingLatencyHigh` | p99 of `GET /v1/files` on the api role above 150 ms for 10 min | warning | API dashboard: latency by node, database pools; traces of slow listings |
| `RustdriveJobsDeadLettered` | the dead-letter count of a job kind grows | warning | `GET /v1/admin/jobs?state=dead`, the job's `last_error`; its trace through `jobs.traceparent` |
| `RustdriveWebhookAutoDisabled` | a webhook subscription was disabled after repeated failures | warning | the subscription's delivery log; tell the tenant |
| `RustdriveAuditVerifyFailed` | `audit.verify` found a broken chain | critical | `rustdrive admin audit verify --tenant <id>`; the `audit.verify_failed` event names the sequence |
| `RustdriveSingletonUnheld` | no node holds a singleton for 60 s | critical | worker pods and their database sessions (lock pool) |
| `RustdriveSingletonSplit` | more than one node holds a singleton for 30 s | critical | lock-pool sessions; network partitions between workers and Postgres |
| `RustdriveSingletonMetricsAbsent` | no worker exports `rustdrive_singleton_held` for 2 min | critical | is any worker running and scraped? |
| `RustdriveGcMissingObjects` | reconciliation found blob rows without a store object | critical | the GC dashboard; the store's health and lifecycle rules (`gc.md`) |
| `RustdriveQuotaPlanSyncStale` | some tenant's plan was last synced over an hour ago, for 5 minutes | warning | the Quotas dashboard's failures by reason; `rustdrive admin quota status --tenant <org>` (`../quotas.md`) |
| `RustdriveQuotaUnknownPlan` | a tenant's entitlements name only plans missing from `quotas.plans`, for 15 minutes | warning | add the plan to `quotas.plans` or set an override (`../quotas.md`) |
| `RustdriveUsageDriftRecurring` | the reconcile corrected 3 or more counters of one scope in a day | warning | the `usage.corrected` events; a write path missing its accounting (`../quotas.md`) |
| `RustdriveRetentionClockSkew` | a shard's database clock and a worker's differ by more than 300 s (`retention.max_clock_skew_seconds`; keep them equal) for 1 min; nothing is deleted automatically | critical | the clocks of the shard's database and of the worker ([how to resume](../retention.md#when-automatic-deletion-stops)) |
| `RustdriveRetentionPaused` | `retention.paused` has been set on a worker for 1 h | warning | set it to `false` once the restore is checked |
| `RustdriveAiGatewayDown` | files have waited for the model gateway, and a worker holds them back, for 15 min | warning | the gateway; the Workers dashboard's requests by outcome ([when the gateway is down](../ai.md#when-the-gateway-is-down)) |
| `RustdriveAiKeyRefused` | the model gateway answered 401 or 403 in the last 15 min | warning | `ai.api_key` and the key's rights at the gateway; restart the workers |
| `RustdriveNotReady` | a node reports a dependency not ready for 2 min; its `catalog` and `shard:<id>` checks alert as the two rules below instead when the node exports `rustdrive_catalog_ready` and `rustdrive_shard_ready` | critical | the node's `/readyz` names the failing dependency |
| `RustdriveShardNotReady` | any node reports a shard not ready for 2 min (one alert per shard) | critical | the shards dashboard; the shard's database, `rustdrive migrate`, its identity (`rustdrive admin shard list`) |
| `RustdriveCatalogNotReady` | any node reports the catalog not ready for 2 min | critical | the catalog database; routing serves cached placements only |
| `RustdriveTenantMoveStuck` | a tenant move stays in one step (other than `planned`, where queued moves wait for the mover, `cleanup_pending`, and the online steps bounded by their own limits: `syncing`, `catching_up`, `post_verifying`) for 30 min | warning | `rustdrive admin tenant move-status`; `move-abort` until `cutting_over` |
| `RustdriveTenantFenceOverBudget` | a tenant's writes stay fenced by a move for 5 min (`move.max_fenced_seconds`; keep the rule's `for` equal to it) | critical | `rustdrive admin tenant move-status`; abort before `cutting_over` if it cannot finish |
| `RustdriveTenantMoveReplicationLagHigh` | an online move's destination trails its source by more than `move.online.fence_max_lag_bytes` or `fence_max_lag_ms` for 30 min (per source shard) | warning | [lag runbook](sharding/online-moves.md#lag-above-the-fence-threshold) |
| `RustdriveTenantMoveRetainedWalHigh` | an online move's slots retain over 80 % of the mover's WAL limit for 5 min | warning | [retained WAL runbook](sharding/online-moves.md#retained-wal-near-the-limit) |
| `RustdriveTenantMoveOrphanedReplication` | a shard's janitor reports replication objects without a running move for 1 h | warning | [orphaned objects runbook](sharding/online-moves.md#orphaned-replication-objects) |
| `RustdriveTenantOnlineFenceSlow` | an online fence lasted more than 2 s | warning | the online-moves dashboard; lag before the fence, `move.online.fence_lock_timeout_ms` |
| `RustdriveTenantMovePostVerifyMismatch` | verification pass 3 found tables that differ after an online cut-over | critical | [mismatch runbook](sharding/online-moves.md#mismatch-after-cut-over-pass-3) |

`RustdriveSingletonUnheld`, `RustdriveSingletonSplit` and `RustdriveJobsDeadLettered` fire per
task (or kind) and shard. The two move alerts count moves per step across the cluster, so fences
of two tenants back to back can fire the fence alert although each stayed within budget; a per-move
step-age or fence-age gauge (not in the contract yet) would remove that. The stuck alert skips the
online steps bounded by their own limits (`syncing`, `catching_up`, `post_verifying`); the fence
alert counts an online move's `final_sync`. The online-move alerts are described in
[`deploy/dashboards/README.md`](../../deploy/dashboards/README.md#alerts).

## Health and readiness

`GET /healthz` answers `200` while the process runs. `GET /readyz` answers `200` when every
dependency of the node's roles answers (database, blob store, identity provider, and the IPFS
node where configured) and `503` naming the failing ones, also while the node drains after a
stop signal (`shutdown.readiness_grace_seconds`), so load balancers stop routing to it before
the listener closes. Serving both on the metrics listener of every role and exporting the
answers as `rustdrive_ready{dependency}` (decision S10) come with the phase-7 health stream
(W2-HEALTH).
