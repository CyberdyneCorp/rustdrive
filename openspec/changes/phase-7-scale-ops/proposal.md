# Proposal

Phase 7 · Scale & ops ([ROADMAP.md](../../../ROADMAP.md)). About 2 weeks.

## Why

Phases 0–6 build every feature on stateless roles, but they are verified mostly on a single node. Before production, Rustdrive has to show that it meets its load targets across several nodes. It also needs to survive node loss without losing uploads, events or audit integrity, reclaim storage safely, be observable, and install repeatably on Kubernetes.

## What Changes

- Prove horizontal scale: 3 API nodes and 2 workers behind a load balancer, with resumable uploads continuing on any node. Listings come from read replicas, with read-your-writes tokens. Cross-node cache invalidation runs from the event stream.
- Elect leaders for singleton tasks (trash purge, blob GC, audit chain writer, checkpoint signer, webhook dispatchers) through Postgres advisory locks, with failover when the holder dies.
- Harden the job queue for multiple workers: leases with heartbeats, per-kind concurrency limits, a dead-letter state with admin requeue.
- Add two-phase blob garbage collection: blobs whose refcount drops to zero are deleted from RustFS only after a grace period, and are revived if referenced again in that window.
- Add observability: OpenTelemetry traces across roles, Prometheus metrics (request latency, per-node bytes/s, queue depth, ReBAC latency, hook and webhook outcomes), structured logs, Sentry errors, health and readiness endpoints per role, and starter dashboards and alerts.
- Add a Helm chart that deploys each role as its own Deployment with autoscaling, plus external Postgres, RustFS, Pyloros and KMS configuration.
- Add load tests (k6 or goose) for the targets in the roadmap, and a chaos test that kills nodes mid-traffic.

## Non-goals

- NATS JetStream or any new event bus (backlog).
- Multi-region active-active deployments.
- Operating RustFS, Postgres or Pyloros themselves; the chart points at them and documents sizing.
- Quotas and usage metering (backlog).

## Capabilities

### New Capabilities

- `horizontal-scale`: stateless multi-node operation, upload resume across nodes, replica reads with read-your-writes, leader election for singleton tasks, multi-worker job processing and the load targets.
- `blob-gc`: two-phase garbage collection of unreferenced blobs with a grace period.
- `observability`: traces, metrics, logs, error reporting, health and readiness per role, dashboards and alerts.
- `kubernetes-deployment`: the Helm chart, role topology, autoscaling, configuration and upgrade path.

### Modified Capabilities

None. Earlier capabilities are not archived yet; this change only adds capabilities.

## Impact

- `bin/rustdrive`: role readiness checks, leader-election runtime, graceful shutdown (drain SSE and uploads).
- `adapters/postgres`: replica pool, LSN tokens, faster takeover for the existing advisory-lock singletons, blob GC states and holds (the dead-letter queue and admin requeue already ship).
- New singleton tasks: `blob.gc`, `blob.reconcile`, `audit.verify`.
- `deploy/image/` (container image), `deploy/helm/rustdrive/`, `deploy/kind/`, `deploy/dashboards/`, `deploy/alerts/`; `loadtest/` with k6 scripts; a chaos test harness.
- REST: no new routes (`GET /v1/admin/jobs` and `POST /v1/admin/jobs/{jobId}/requeue` already ship); the `X-Rustdrive-Consistency` header on writes and listings.
- CI: a nightly multi-node load and chaos job.
