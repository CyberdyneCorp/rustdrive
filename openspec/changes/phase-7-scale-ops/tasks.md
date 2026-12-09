# Tasks

## 1. Multi-node runtime

- [x] 1.1 Make the shipped `SingletonLock` meet the 30 s takeover (streams.md S2, S3): standby nodes poll every 10 s whatever the task interval, the holder re-checks every 10 s, the lock session sets TCP keepalives, locks use a dedicated pool, and `rustdrive_singleton_held{task}` is exported; verify with tests that terminate the holder's backend and blackhole its connection and see takeover within 30 s for a 15-minute task
- [x] 1.2 Prove the audit chain cannot fork with two writers (primary key and `audit_check_link` trigger, S4): run two `AuditWriter`s with independent locks on one database; verify that only `conflict` errors occur, no audited event is lost and `verify_chain` passes
- [x] 1.3 Verify the shipped job queue across processes (leases, heartbeats, reclaim, cluster-wide per-kind caps, dead letters; S5): kill a worker process with `SIGKILL` mid-job and check that the job runs again after the lease with its effect applied once, and that retry exhaustion dead-letters it
- [x] 1.4 Keep `GET /v1/admin/jobs?state=dead` and `POST /v1/admin/jobs/{jobId}/requeue` (shipped behind `drive.admin.jobs`) covered in the multi-node suite; verify a tenant admin can requeue on any API node and a member gets 403
- [x] 1.5 Add the optional replica pool, `UnitOfWork::begin_read` and `X-Rustdrive-Consistency` LSN tokens for listing and metadata reads, echoed by the web app and the client crate (S7); verify read-after-create with a replica delayed by `recovery_min_apply_delay = 2s`, and identical behaviour with no replica configured
- [x] 1.6 Verify the shipped decision-cache invalidator across API pods under load; no metadata cache is added (S6); verify that a permission removed on pod B is denied on pod A within 2 s while the listing scenario runs
- [ ] 1.7 Extend the shipped graceful shutdown to every role through the observability listener's readiness (S10); verify a rolling restart of API pods under load produces no 5xx
- [x] 1.8 Document the multi-node topology and failover behavior in `docs/ops/scaling.md`
- [x] 1.9 Switch the `audit.verify` chain reads (`wiring/audit_verify.rs`, S14) to the read pool (`begin_read`); its progress writes and `audit.verify_failed` events stay on the primary; verify a run against the 2 s delayed replica still verifies every chain

## 2. Blob GC

- [x] 2.1 Add `gc_candidate_at`, `gc_revived_at` and the `collecting` state with a refcount trigger and a back-fill of existing zero rows (S8); verify with tests that a drop to zero marks, a dedup hit clears the mark, and an increase on a `collecting` row is rejected
- [x] 2.2 Implement the `blob.gc` singleton (claim to `collecting`, then delete under the object-key lock, S9) with holds from site snapshots, pins in `pinning`, archives in `pending` and building sites (S11), including unreferenced shredded blobs; verify deletion after the grace period, survival within it, a site-snapshot hold, and the concurrent-reference race (property test)
- [x] 2.3 Implement the `blob.reconcile` singleton with `blob_orphan_sightings` and dry-run mode (S9); verify that an orphan staging object is deleted, a missing object raises an alert and keeps its row, and dry run deletes nothing
- [x] 2.4 Export GC metrics; verify the counters change in the GC tests
- [x] 2.5 Document GC settings and dry run in `docs/ops/gc.md`
- [x] 2.6 Take the object-key advisory lock and re-check the object after it in every new-blob path (simple, resumable and file-request uploads), deleting staging objects only after commit (S9); verify that an upload of the same content during a sweep, in every interleaving, never commits a version whose object is missing
- [x] 2.7 Implement the phase-6 hold sources and their indexes after phase-6 wave 2 has merged (S11); verify that a pin in `pinning`, an archive in `pending` and any site snapshot hold their blob, and that a `pinned` pin does not

## 3. Observability

- [x] 3.1 Serve `/healthz` and `/readyz` on the observability listener for every role, with named dependency checks (including phase 6's IPFS rule) and drain behavior (S10); verify a 503 naming the identity provider on an `s3` node when Pyloros is stopped
- [x] 3.2 Add OpenTelemetry tracing across roles with W3C propagation to workers and the hook worker; verify that one trace links an upload, its job and its hook run
- [x] 3.3 Add the redaction layer and a CI scan of traces and logs from the end-to-end suite for tokens, secrets, DEKs and fixture plaintext; verify the scan passes and fails on a planted secret
- [x] 3.4 Add the Prometheus metrics of the contract in `deploy/observability/metrics.yaml` (S12), including per-node bytes through the encryption pipeline per interface; verify a 1 GB download increases the counter by at least 1 GB and a scrape exposes every contract name of its role
- [x] 3.5 Add JSON logs with trace IDs and Sentry reporting with PII scrubbing; verify that a forced 500 has matching trace IDs in its log and error report
- [x] 3.6 Add Grafana dashboards and Prometheus alert rules under `deploy/`; verify the rules with `promtool test rules`, including the dead-letter alert
- [x] 3.7 Document metrics, dashboards and alerts in `docs/ops/observability.md`
- [x] 3.8 Add the `audit.verify` singleton verifying each tenant's chain incrementally and exporting `rustdrive_audit_verify_failures_total` (S14); verify a tampered chain increments the counter and writes `audit.verify_failed`

## 4. Helm chart

- [x] 4.1 Create `deploy/helm/rustdrive` with one Deployment per role, per-role replicas, resources, HPA and role toggles; verify with `helm lint` and `helm template` snapshot tests
- [x] 4.2 Add values for external Postgres (primary + replicas), S3 store, Pyloros, KMS, IPFS Cluster and ClamAV, with secrets from Secrets or an external store; verify a rendered-manifest test finds no secrets in ConfigMaps
- [x] 4.3 Add separate app and sites ingresses and the registrable-domain check; verify rendering fails for `app.example.com` + `sites.example.com`
- [ ] 4.4 Add the pre-upgrade migration Job with a lock, PDBs and preStop drain; verify a rolling upgrade on kind under 50% load with no 5xx
- [x] 4.5 Add the hooks-role security context and a NetworkPolicy with no egress and ingress only from api and worker pods (S16); verify on kind that a hooks pod cannot reach Postgres or any external address
- [x] 4.6 Document installation, sizing of the reference deployment and upgrades in `docs/ops/helm.md`
- [x] 4.7 Add the container image (`deploy/image/Dockerfile`: pinned builder and distroless runtime, non-root, a `test-tools` stage with `test_issuer`) and check its `FROM` pins (S15); verify the image builds in CI and runs `rustdrive --version` as UID 65532
- [ ] 4.8 Add the kind test environment (`deploy/kind/`: pinned node image, Postgres primary and delayed replica, 4-node RustFS, Vault, `test_issuer`) with up and down scripts (S17); verify the chart installs the reference topology and the API smoke test passes

## 5. Load and chaos tests

- [x] 5.1 Write k6 scenarios for p99 folder listing and aggregate encrypted download throughput; verify they run against compose and emit a JSON report
- [x] 5.2 Generalize `resumable_5gb.rs` to a load-balanced endpoint and a configurable restart command (S17); verify the 5 GB tus upload survives a forced restart of the serving API pod and the committed SHA-256 matches the source
- [ ] 5.3 Build the chaos harness (kill API, worker, leader and one RustFS pod during load); verify it asserts no lost uploads, exactly-once job effects, `audit verify` success and no 5xx beyond the retry budget
- [ ] 5.4 Add a nightly CI job that deploys the reference topology (3 API + 2 workers) and runs load and chaos tests, storing reports as artifacts; verify one green run
- [x] 5.5 Document how to run load and chaos tests locally in `loadtest/README.md`
- [x] 5.6 Pin k6, kind and its node image, kubectl, Helm, helm-unittest and promtool by version and SHA-256 in `deploy/ops-tools.env`, fetched into `.compat/tools` by `scripts/fetch_ops_tools.sh` (S20); verify a wrong checksum fails before extraction

## 6. Exit gate

- [ ] 6.1 Verify the load targets on the documented reference cluster (S18) with 3 API + 2 worker nodes, committing the reports under `docs/ops/reference-runs/`: p99 listing < 150 ms, 5 GB upload survives a node restart, aggregate encrypted download ≥ 500 MB/s
- [ ] 6.2 Verify the chaos test passes on the reference cluster, including two kills of the `audit.writer` holder and a node partition, that `rustdrive_singleton_held` never shows two writers, and that `audit verify` succeeds afterwards for every tenant (ROADMAP security note)
- [ ] 6.3 Run the Playwright suite against the Helm-deployed reference topology; verify the upload, share, file request and publish flows pass
- [x] 6.4 Run `openspec validate phase-7-scale-ops --strict`, `cargo clippy -D warnings` and the full test suite; verify they are green
- [ ] 6.5 Mark phase 7 in `ROADMAP.md` with links to the reference-run reports
