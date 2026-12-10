# Dashboards and alerts

Grafana dashboards (`deploy/dashboards/*.json`) and Prometheus rules (`deploy/alerts/rules.yaml`)
for a rustdrive installation (phase 7, task 3.6). They read only the metrics of the contract
`deploy/observability/metrics.yaml`, scraped from each node's observability listener.

| Dashboard | uid | Shows |
| --- | --- | --- |
| `api.json` | `rustdrive-api` | Requests per role and status, 5xx ratio, folder-listing p50/p99 against 150 ms, SSE streams, pools, readiness |
| `workers.json` | `rustdrive-workers` | Singleton holders, webhook deliveries and auto-disables, upload hooks, audit verification |
| `storage.json` | `rustdrive-storage` | Upload and download throughput per interface and node |
| `authz.json` | `rustdrive-authz` | ReBAC backend checks, decision cache, replica read routing |
| `jobs.json` | `rustdrive-jobs` | Job backlog, oldest ready job, outcomes, dead letters |
| `gc.json` | `rustdrive-gc` | Blob GC candidates, deletions, reclaimed bytes, holds, orphans, missing objects, dry runs |
| `shards.json` | `rustdrive-shards` | Shard and catalog readiness, per-shard pools, jobs, replica reads and singletons, routing cache and retries, tenant moves and fenced time |

Shards (phase 8): `api.json`, `workers.json`, `authz.json`, `jobs.json` and `shards.json` have a
`shard` variable (multi-valued, All as `.*`, so series without a `shard` label from a node of
one database still show) and filter the per-shard series with `shard=~"$shard"`;
`check_dashboards.py` checks both. No dashboard names a tenant.

## Installing

Mount this directory into Grafana and copy `provisioning/dashboards/rustdrive.yaml` (and, if you
have no Prometheus data source yet, `provisioning/datasources/prometheus.yaml` with its `url`
changed) into Grafana's provisioning directory. The dashboards land in the `Rustdrive` folder and
pick their data source through a `datasource` variable. Load `deploy/alerts/rules.yaml` as a
Prometheus rule file; it also defines the recording rules the alerts use (the dashboards query the
raw metrics).

Scrape every node at an interval of 15 s or less. `RustdriveSingletonSplit` waits 30 s, which
covers one scrape of overlap during a normal failover (the old holder's last sample outlives its
release by one interval); with a longer interval, raise its `for` to two intervals.

`GET /v1/files` serves both folder listings (`parentId`) and searches (`q`), and the request
metrics record only the route template, so the listing p99 (dashboard panel and
`RustdriveListingLatencyHigh`) includes searches.

## Alerts

| Alert | Severity | Fires when |
| --- | --- | --- |
| `RustdriveListingLatencyHigh` | warning | p99 of `GET /v1/files` (listings and searches) on the api role is above 150 ms for 10 min |
| `RustdriveJobsDeadLettered` | warning | A job of some kind moved to the dead-letter state |
| `RustdriveWebhookAutoDisabled` | warning | A webhook subscription was disabled after repeated failures |
| `RustdriveAuditVerifyFailed` | critical | `audit.verify` found a broken audit chain |
| `RustdriveSingletonUnheld` | critical | No node holds a singleton for 60 s |
| `RustdriveSingletonSplit` | critical | More than one node holds a singleton for 30 s |
| `RustdriveSingletonMetricsAbsent` | critical | No worker exports singleton state for 2 min |
| `RustdriveGcMissingObjects` | critical | `blob.reconcile` found blob rows without a store object |
| `RustdriveNotReady` | critical | A node's dependency check has failed for 2 min (its catalog and shard checks alert below instead when the node exports the per-shard gauges) |
| `RustdriveShardNotReady` | critical | Any node has reported a shard not ready for 2 min; one alert per shard |
| `RustdriveCatalogNotReady` | critical | Any node has reported the catalog not ready for 2 min |
| `RustdriveTenantMoveStuck` | warning | A tenant move has stayed in one step (not `planned` or `cleanup_pending`) for 30 min |
| `RustdriveTenantFenceOverBudget` | critical | A tenant's writes have been fenced by a move for 5 min |

The singleton and dead-letter alerts aggregate per shard as well as per task or kind. The fence
alert's `for` is the fence budget: keep it equal to `move.max_fenced_seconds` (default 300 s).
Both move alerts read `rustdrive_tenant_moves`, a count of moves per step across the cluster:
fences of two tenants back to back read as one fence, so the fence alert can fire although each
stayed within budget, and two moves passing through one step back to back read as one stuck move.
Moves queued in `planned` wait for the mover (one at a time) and do not count as stuck.

The API dashboard's readiness panels are per node and stay unfiltered by `$shard`: node-level
dependencies (blob store, KMS, identity provider) have no `shard` label.

## Checks

```sh
scripts/fetch_ops_tools.sh promtool                      # pinned promtool into .compat/tools/bin
.compat/tools/bin/promtool check rules deploy/alerts/rules.yaml
.compat/tools/bin/promtool test rules deploy/alerts/tests/*.yaml
python3 scripts/check_dashboards.py --promtool .compat/tools/bin/promtool
python3 -m unittest discover -s scripts -p 'test_*dashboards.py'
python3 scripts/check_metrics_contract.py              # only contract metric names
python3 scripts/smoke_grafana_dashboards.py            # needs Docker: pinned Grafana loads them all
```

`.github/workflows/observability.yml` runs all of them. The Grafana image of
`compose.smoke.yaml` is pinned by tag and digest because the dashboard schema changes between
Grafana versions; bump it together with any dashboard re-export.
