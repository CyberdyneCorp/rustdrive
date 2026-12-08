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

## Installing

Mount this directory into Grafana and copy `provisioning/dashboards/rustdrive.yaml` (and, if you
have no Prometheus data source yet, `provisioning/datasources/prometheus.yaml` with its `url`
changed) into Grafana's provisioning directory. The dashboards land in the `Rustdrive` folder and
pick their data source through a `datasource` variable. Load `deploy/alerts/rules.yaml` as a
Prometheus rule file; it also defines the recording rules the listing alert and the API dashboard
use.

## Alerts

| Alert | Severity | Fires when |
| --- | --- | --- |
| `RustdriveListingLatencyHigh` | warning | p99 of `GET /v1/files` on the api role is above 150 ms for 10 min |
| `RustdriveJobsDeadLettered` | warning | A job of some kind moved to the dead-letter state |
| `RustdriveWebhookAutoDisabled` | warning | A webhook subscription was disabled after repeated failures |
| `RustdriveAuditVerifyFailed` | critical | `audit.verify` found a broken audit chain |
| `RustdriveSingletonUnheld` | critical | No node holds a singleton for 60 s |
| `RustdriveSingletonSplit` | critical | More than one node holds a singleton for 30 s |
| `RustdriveSingletonMetricsAbsent` | critical | No worker exports singleton state for 2 min |
| `RustdriveGcMissingObjects` | critical | `blob.reconcile` found blob rows without a store object |
| `RustdriveNotReady` | critical | A node's dependency check has failed for 2 min |

## Checks

```sh
scripts/fetch_ops_tools.sh promtool                      # pinned promtool into .compat/tools/bin
.compat/tools/bin/promtool check rules deploy/alerts/rules.yaml
.compat/tools/bin/promtool test rules deploy/alerts/tests/*.yaml
python3 scripts/check_dashboards.py --promtool .compat/tools/bin/promtool
python3 scripts/check_metrics_contract.py              # only contract metric names
python3 scripts/smoke_grafana_dashboards.py            # needs Docker: pinned Grafana loads them all
```

`.github/workflows/observability.yml` runs all of them. The Grafana image of
`compose.smoke.yaml` is pinned by tag and digest because the dashboard schema changes between
Grafana versions; bump it together with any dashboard re-export.
