# Dashboards and alerts

Grafana dashboards (`deploy/dashboards/*.json`) and Prometheus rules (`deploy/alerts/rules.yaml`)
for a rustdrive installation (phase 7, task 3.6). They read only the metrics of the contract
`deploy/observability/metrics.yaml`, scraped from each node's observability listener.

| Dashboard | uid | Shows |
| --- | --- | --- |
| `api.json` | `rustdrive-api` | Requests per role and status, 5xx ratio, folder-listing p50/p99 against 150 ms, SSE streams, pools, readiness |
| `workers.json` | `rustdrive-workers` | Singleton holders, webhook deliveries and auto-disables, upload hooks, audit verification, thumbnail decodes and requests, model gateway requests, waiting files and tokens |
| `storage.json` | `rustdrive-storage` | Upload and download throughput per interface and node |
| `authz.json` | `rustdrive-authz` | ReBAC backend checks, decision cache, replica read routing |
| `jobs.json` | `rustdrive-jobs` | Job backlog, oldest ready job, outcomes, dead letters |
| `gc.json` | `rustdrive-gc` | Blob GC candidates, deletions, reclaimed bytes, holds, orphans, missing objects, dry runs |
| `quotas.json` | `rustdrive-quotas` | Plan sync staleness, failures and unknown plans; usage reconcile corrections, drift and duration; quota refusals |
| `retention.json` | `rustdrive-retention` | Pause and clock skew of automatic deletion, active legal holds, pruned versions, refused deletions |
| `shards.json` | `rustdrive-shards` | Shard and catalog readiness, per-shard pools, jobs, replica reads and singletons, routing cache and retries, tenant moves and fenced time |
| `online-moves.json` | `rustdrive-online-moves` | Online tenant moves (phase 9): moves by step, tables by sync state, replication lag, retained WAL and apply errors per source shard, orphaned replication objects, online fence duration and attempts, step durations, post-cut-over verification |

Shards (phase 8): `api.json`, `workers.json`, `authz.json`, `jobs.json`, `shards.json`,
`retention.json` and `online-moves.json` (its source shard) have a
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
| `RustdriveRetentionClockSkew` | critical | A shard's database clock and a worker's have differed by more than 300 s for 1 min, so nothing is deleted automatically; one alert per shard |
| `RustdriveRetentionPaused` | warning | `retention.paused` has been set on a worker for 1 h |
| `RustdriveNotReady` | critical | A node's dependency check has failed for 2 min (its catalog and shard checks alert below instead when the node exports the per-shard gauges) |
| `RustdriveShardNotReady` | critical | Any node has reported a shard not ready for 2 min; one alert per shard |
| `RustdriveCatalogNotReady` | critical | Any node has reported the catalog not ready for 2 min |
| `RustdriveTenantMoveStuck` | warning | A tenant move has stayed in one step (not `planned`, `cleanup_pending`, or the online `syncing`, `catching_up` and `post_verifying`) for 30 min |
| `RustdriveTenantFenceOverBudget` | critical | A tenant's writes have been fenced by a move for 5 min |
| `RustdriveTenantMoveReplicationLagHigh` | warning | An online move's destination has trailed its source by more than the fence's lag limits (16 MiB or 500 ms) for 30 min; one alert per source shard |
| `RustdriveTenantMoveRetainedWalHigh` | warning | An online move's slots have retained over 80 % of the WAL the mover allows (0.5 x a 32 GiB `max_slot_wal_keep_size`) for 5 min |
| `RustdriveTenantMoveOrphanedReplication` | warning | A shard's replication janitor has reported replication objects without a running move for 1 h |
| `RustdriveTenantOnlineFenceSlow` | warning | An online fence lasted more than 2 s (the p99 target) |
| `RustdriveTenantMovePostVerifyMismatch` | critical | Verification pass 3 found tables that differ after an online cut-over (fires for 1 h) |

The singleton and dead-letter alerts aggregate per shard as well as per task or kind. The fence
alert's `for` is the fence budget: keep it equal to `move.max_fenced_seconds` (default 300 s).
Both move alerts read `rustdrive_tenant_moves`, a count of moves per step across the cluster:
fences of two tenants back to back read as one fence, so the fence alert can fire although each
stayed within budget, and two moves passing through one step back to back read as one stuck move.
Moves queued in `planned` wait for the mover (one at a time) and do not count as stuck, nor do
the online steps bounded by their own limits: `syncing` and `catching_up` (up to
`move.online.max_sync_hours`; the lag alert covers a destination that does not keep up) and
`post_verifying` (up to `move.online.post_verify_timeout_seconds`). An online move fences
through `final_sync`, which the fence alert counts.

Online moves (phase 9, decision L18): the node running a move reports its replication gauges
and keeps a lost move's last values until it restarts, so the lag and retained-WAL alerts read
only the node holding `tenants.mover`, and the orphan alert only the node holding the shard's
`moves.replication_janitor`. Keep the lag thresholds equal to `move.online.fence_max_lag_bytes`
and `move.online.fence_max_lag_ms`. The mover's WAL limit is not exported: set the literal of
`RustdriveTenantMoveRetainedWalHigh` to 0.8 x `move.online.max_retained_wal_fraction` x the
smallest source shard's `max_slot_wal_keep_size`. The fence and mismatch alerts also fire on a
node's first slow fence or first mismatch, whose series start above zero.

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
