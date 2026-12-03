# Design

## Context

All roles were designed stateless from phase 0 (D4): upload state is in Postgres and RustFS multipart, jobs are in the Postgres queue (D6), and events fan out with `LISTEN/NOTIFY` (D9, phase 5). Earlier phases tested mostly on one node of each role. This phase hardens the multi-node paths, adds the operational surface (GC, telemetry, Helm) and proves the load targets. Reference: [docs/architecture.md](../../../docs/architecture.md), "Storage pipelines & horizontal scale".

## Goals / Non-Goals

**Goals:**
- Meet the three load targets on 3 API + 2 worker nodes and keep them in a nightly CI job.
- Survive node loss without losing uploads, jobs, events or audit-chain integrity.
- Reclaim storage safely and make the system observable and installable.

**Non-Goals:**
- New infrastructure (NATS, Redis are optional and not required), multi-region, managing the stateful dependencies.

## Decisions

### Leader election through Postgres advisory locks (D6)
A `LeaderElection` port with a Postgres adapter: each singleton task holds a session-level `pg_try_advisory_lock(hash(task, tenant?))` on a dedicated connection and renews a `leases` row with a heartbeat every 5 s. If the connection drops, Postgres releases the lock, and a follower polling every 10 s takes over within 30 s. The audit writer additionally re-reads the chain head inside its append transaction (`SELECT … FOR UPDATE` on the tenant head row), so even a split-brain moment cannot fork the chain: a second writer would fail the head check.

### Job leases, heartbeats and dead letters (D6)
Jobs are claimed with `FOR UPDATE SKIP LOCKED` and set `locked_until = now() + lease`; long jobs heartbeat. Expired leases are reclaimable. Handlers are idempotent by job ID: side effects record the job ID, for example `webhook-id` or `blob` state transitions. Per-kind concurrency is a semaphore per node from config. Exhausted retries move to `state = 'dead'`, exposed via `/v1/admin/jobs`.

### Replica reads with LSN tokens
The Postgres adapter keeps a primary pool and a replica pool behind PgBouncer. Writes return `X-Rustdrive-Consistency: <pg_current_wal_lsn()>`. A read carrying it goes to a replica only if `pg_last_wal_replay_lsn() >= token`. Otherwise it waits up to 200 ms and then falls back to the primary. Only listing and metadata read use cases accept the token, which keeps authz-critical writes on the primary.

### Cache invalidation from events (D9)
The phase-5 `EventBus` wake-up also drives a per-node invalidator: `permission.*` events drop decision-cache entries for the node subtree, and `metadata.updated` drops metadata cache entries. The decision cache TTL stays at a few seconds as a backstop, so a lost notification is bounded.

### Two-phase blob GC (D3)
Version deletion decrements `refcount` in the same transaction; when it reaches zero, it sets `gc_candidate_at = now()`. `blob.gc.mark` (leader) lists candidates older than the grace period. `blob.gc.sweep` claims each with `SELECT … FOR UPDATE` and re-checks `refcount = 0` and the absence of references from uploads in progress, site snapshots and pending IPFS/Arweave jobs; only then does it delete the RustFS object and the row. The upload dedup path takes the same row lock and increments the refcount, clearing `gc_candidate_at`, so the two serialize. Reconciliation lists RustFS keys by prefix and compares them with `blobs`. Ports: `BlobStore`, `BlobRepo`, `LeaderElection`.

### Observability stack
`tracing` with an OpenTelemetry OTLP exporter, `metrics` with a Prometheus exporter on a separate port, JSON logs, and Sentry with PII scrubbing. A redaction layer drops span and log fields named in a deny list (authorization, secret, token, dek, password) and never records body bytes. Throughput is counted in the streaming encrypt/decrypt adapters, so the numbers reflect real bytes per node. Dashboards ship as Grafana JSON and alerts as Prometheus rules under `deploy/`.

### Helm chart
One chart, one Deployment per role, the same image, with `--role` set per workload. HPA on CPU and, for streaming roles, on the bytes/s metric through a custom metrics adapter (optional). Migrations run in a `pre-upgrade` hook Job that takes `pg_advisory_lock(migrations)`. PodDisruptionBudgets and `preStop` drain match the graceful shutdown. The hooks role gets a restricted security context and a NetworkPolicy allowing egress only to the egress proxy. The chart's `values.schema.json` validates domains, and a template helper rejects a sites domain sharing a registrable domain with the app.

### Load and chaos testing
k6 for HTTP scenarios (listing p99, download throughput) and a Rust goose or custom client for the 5 GB tus upload with a forced node restart. The chaos harness (on kind or a cloud test cluster) kills random API and worker pods, the leader pod and a RustFS node during load. It then asserts zero lost uploads, the exactly-once effects of jobs, `audit verify` success and no 5xx beyond the retry budget.

## Risks / Trade-offs

| Risk (register) | Mitigation in this change |
| --- | --- |
| Large files through API nodes (encryption rules out presigned access) | Backpressured streaming verified under load; per-node bytes/s metrics; HPA on throughput; aggregate ≥ 500 MB/s target on 3 nodes enforced in nightly CI |
| Audit chain contention or forks across nodes | Advisory-lock leader election for the writer plus a head-row lock inside the append transaction; signed checkpoints; `audit verify` after every load and chaos run |
| Replica lag shows stale listings | LSN consistency tokens with a primary fallback; only read use cases accept replicas |
| GC deletes data still in use | Grace period, transactional re-check, references from snapshots and pending jobs counted, dry-run mode, missing-object alerts instead of auto-repair |
| Telemetry leaks sensitive data | Redaction layer with a deny list; a CI scan of collected spans and logs for tokens, secrets and fixture plaintext |
| Load targets depend on hardware | The reference deployment is documented (instance types, RustFS nodes, Postgres size) so results are comparable run to run |
