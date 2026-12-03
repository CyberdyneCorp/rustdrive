# Tasks

## 1. Multi-node runtime

- [ ] 1.1 Implement the `LeaderElection` port with the advisory-lock adapter and lease heartbeats; move trash purge, GC, the audit writer, the checkpoint signer and webhook dispatchers onto it; verify with a test that kills the leader connection and sees takeover within 30 s
- [ ] 1.2 Add the audit head-row lock inside the append transaction; verify with a test that runs two writers concurrently and checks that `audit verify` passes
- [ ] 1.3 Harden the job queue: lease heartbeats, expired-lease reclaim, per-kind per-node concurrency limits, dead-letter state; verify with tests for a killed worker (job runs once) and retry exhaustion
- [ ] 1.4 Add `GET /v1/admin/jobs?state=dead` and `POST /v1/admin/jobs/{id}/requeue`; verify a tenant admin can requeue and a non-admin gets 403
- [ ] 1.5 Add the replica pool and LSN consistency tokens for listing and metadata reads; verify read-after-create with injected 2 s replica lag
- [ ] 1.6 Add the event-driven cache invalidator; verify that a permission removed on node B is denied on node A within 2 s
- [ ] 1.7 Implement graceful shutdown (readiness off, drain, SSE close, lease release); verify a rolling restart under load produces no 5xx
- [ ] 1.8 Document the multi-node topology and failover behavior in `docs/ops/scaling.md`

## 2. Blob GC

- [ ] 2.1 Add `gc_candidate_at` handling on refcount changes and revival on dedup; verify with tests that a dedup hit clears the mark
- [ ] 2.2 Implement `blob.gc.mark` and `blob.gc.sweep` with the transactional re-check and references from uploads, snapshots and pending IPFS/Arweave jobs; verify deletion after the grace period, survival within it, a site-snapshot hold, and the concurrent-reference race (property test)
- [ ] 2.3 Implement orphan reconciliation and dry-run mode; verify that an orphan staging object is deleted, a missing object raises an alert and keeps its row, and dry run deletes nothing
- [ ] 2.4 Export GC metrics; verify the counters change in the GC tests
- [ ] 2.5 Document GC settings and dry run in `docs/ops/gc.md`

## 3. Observability

- [ ] 3.1 Add `/healthz` and `/readyz` per role with named dependency checks and drain behavior; verify a 503 naming Pyloros when it is stopped
- [ ] 3.2 Add OpenTelemetry tracing across roles with W3C propagation to workers and the hook worker; verify that one trace links an upload, its job and its hook run
- [ ] 3.3 Add the redaction layer and a CI scan of traces and logs from the end-to-end suite for tokens, secrets, DEKs and fixture plaintext; verify the scan passes and fails on a planted secret
- [ ] 3.4 Add the Prometheus metrics listed in the spec, including per-node encrypted bytes/s; verify a 1 GB download increases the counter by at least 1 GB
- [ ] 3.5 Add JSON logs with trace IDs and Sentry reporting with PII scrubbing; verify that a forced 500 has matching trace IDs in its log and error report
- [ ] 3.6 Add Grafana dashboards and Prometheus alert rules under `deploy/`; verify the rules with `promtool test rules`, including the dead-letter alert
- [ ] 3.7 Document metrics, dashboards and alerts in `docs/ops/observability.md`

## 4. Helm chart

- [ ] 4.1 Create `deploy/helm/rustdrive` with one Deployment per role, per-role replicas, resources, HPA and role toggles; verify with `helm lint` and `helm template` snapshot tests
- [ ] 4.2 Add values for external Postgres (primary + replicas), S3 store, Pyloros, KMS, IPFS Cluster and ClamAV, with secrets from Secrets or an external store; verify a rendered-manifest test finds no secrets in ConfigMaps
- [ ] 4.3 Add separate app and sites ingresses and the registrable-domain check; verify rendering fails for `app.example.com` + `sites.example.com`
- [ ] 4.4 Add the pre-upgrade migration Job with a lock, PDBs and preStop drain; verify a rolling upgrade on kind under 50% load with no 5xx
- [ ] 4.5 Add the hooks-role security context and NetworkPolicy; verify on kind that a hooks pod cannot reach Postgres
- [ ] 4.6 Document installation, sizing of the reference deployment and upgrades in `docs/ops/helm.md`

## 5. Load and chaos tests

- [ ] 5.1 Write k6 scenarios for p99 folder listing and aggregate encrypted download throughput; verify they run against compose and emit a JSON report
- [ ] 5.2 Write the 5 GB tus upload scenario with a forced API node restart mid-upload; verify the committed SHA-256 matches the source
- [ ] 5.3 Build the chaos harness (kill API, worker, leader and one RustFS pod during load); verify it asserts no lost uploads, exactly-once job effects, `audit verify` success and no 5xx beyond the retry budget
- [ ] 5.4 Add a nightly CI job that deploys the reference topology (3 API + 2 workers) and runs load and chaos tests, storing reports as artifacts; verify one green run
- [ ] 5.5 Document how to run load and chaos tests locally in `loadtest/README.md`

## 6. Exit gate

- [ ] 6.1 Verify the load targets on 3 API + 2 worker nodes: p99 listing < 150 ms, 5 GB upload survives a node restart, aggregate encrypted download ≥ 500 MB/s
- [ ] 6.2 Verify the chaos test passes and `audit verify` succeeds afterwards for every tenant
- [ ] 6.3 Run the Playwright suite against the Helm-deployed reference topology; verify the upload, share, file request and publish flows pass
- [ ] 6.4 Run `openspec validate phase-7-scale-ops --strict`, `cargo clippy -D warnings` and the full test suite; verify they are green
