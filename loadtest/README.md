# Load tests

The phase-7 load tests (tasks 5.1, 5.2 and 5.5 of `openspec/changes/phase-7-scale-ops`) measure the load targets of the horizontal-scale spec ("Load targets"):

| Target | How | Reference cluster (`thresholds/reference.json`) | Nightly kind (`thresholds/kind.json`) |
| --- | --- | --- | --- |
| p99 folder listing | `k6/listing.js`: every VU walks a folder of 1,000 children, 100 per page; each page is one sample | < 150 ms | < 400 ms |
| Aggregate encrypted download | `k6/download.js`: every VU downloads the seeded large files; the summed plaintext bytes over the run's duration, in MB/s (10^6 bytes). Downloads in flight when the duration ends run to completion (`gracefulStop`, `k6/lib/executor.js`) and count, as does their time. Every byte is decrypted by the serving API node | ≥ 500 MB/s | ≥ 60 MB/s |
| A 5 GB resumable upload survives a node restart | `crates/bin/rustdrive/tests/resumable_5gb.rs` against the cluster's endpoint, with a kill command | 5 GiB | 1 GiB |
| No server errors under load | every scenario counts 5xx answers and failed checks | 0 | 0 |

The reference cluster proves the targets; the nightly kind job runs the same scenarios with scaled thresholds as a regression signal (decision S18). `thresholds/compose.json` holds tiny limits for a laptop: it shows the scenarios run, not that a target is met. The chaos harness (`loadtest/chaos/`) runs `k6/mixed.js` (listings, downloads and small uploads at once) while it kills pods.

Uploads stay in Rust: k6's JavaScript runtime cannot hold a 5 GB body.

## Layout

| Path | What |
| --- | --- |
| `k6/listing.js`, `k6/download.js`, `k6/mixed.js` | The scenarios |
| `k6/quota_uploads.js`, `local/quota-overhead.sh` | 200 concurrent uploads into one organization with and without quotas, and the p95 they add (`k6/lib/compare_overhead.py`; [reference runs](../docs/ops/reference-runs/README.md#quota-overhead)) |
| `local/thumbnail-load.sh`, `local/thumbnail_grid.py` | The same uploads with thumbnails on and off, and a folder of 500 photos opened while virus scans and webhook deliveries run, with every job kind's wait ([reference runs](../docs/ops/reference-runs/README.md#thumbnail-load)) |
| `k6/lib/` | Configuration, executors, API calls and metrics, the report (`report.js`, tested with `executor.js` by `report_test.js`), and `merge_summaries.py`, which adds up the reports of several k6 processes |
| `seed/seed.py` | Creates what the scenarios read, over the public API with the `rustdrive` CLI |
| `thresholds/*.json` | One profile per environment: the limits (`thresholds`), the load (`load`: VUs and duration per scenario) and what to seed (`seed`) |
| `local/cluster.sh`, `local/lb.py` | A cluster of API nodes behind a round-robin balancer on this machine, on the compose stack's Postgres and RustFS |
| `local/run-scenarios.sh` | Seeds a server and runs the scenarios against it, one report each |
| `reference/run.sh`, `reference/report.py` | The exit gate on the reference cluster: scenarios, per-node rates, the 5 GiB upload, chaos with holder samples, the web suite, and the verdict ([../docs/ops/reference-runs/README.md](../docs/ops/reference-runs/README.md)) |

## Run locally

Everything below runs from a clean checkout at the repository root, against the compose stack ([deploy/README.md](../deploy/README.md)): `docker compose -f deploy/compose.yaml up -d --wait`. It needs `bash`, `curl`, `jq`, `openssl`, `psql` and `python3`.

**Tools.** k6 is pinned by version and SHA-256 in `deploy/ops-tools.env` and fetched into `.compat/tools/` (git-ignored, outside `target/`) by `scripts/fetch_ops_tools.sh` (decision S20):

```bash
scripts/fetch_ops_tools.sh k6
export PATH="$PWD/.compat/tools/bin:$PATH"
k6 version
```

The pins cover Linux on amd64 (as CI runs) and macOS on arm64. On another platform, download the k6 v2.4.0 archive for it from the [release page](https://github.com/grafana/k6/releases/tag/v2.4.0), check it against the release's `k6-v2.4.0-checksums.txt`, and put the binary in `.compat/tools/bin/`.

**Binaries.** The cluster serves the release build (a debug build is several times slower and only good for checking the scripts):

```bash
cargo build --release -p rustdrive --bin rustdrive --example test_issuer
```

**Cluster.** `local/cluster.sh` creates a database of its own on the server `LOADTEST_ADMIN_DATABASE_URL` names, starts the test issuer, two API nodes (`-n` for more) and the balancer, runs the command after `--` with the cluster's settings in its environment, then stops everything and drops the database:

```bash
export LOADTEST_ADMIN_DATABASE_URL=postgres://rustdrive:rustdrive@127.0.0.1:25432/rustdrive
export LOADTEST_BLOB_ENDPOINT=http://127.0.0.1:29000
```

The command sees `LOADTEST_URL` (the balancer), `LOADTEST_NODE_URLS`, `LOADTEST_TOKEN_FILE` (a member's token), `LOADTEST_KILL_CMD` (SIGKILL to every API node; a supervisor restarts each, as a Deployment would) and `LOADTEST_RUSTDRIVE` (the binary). `local/run-scenarios.sh` seeds the cluster and runs the three scenarios, one report each:

```bash
loadtest/local/cluster.sh -- \
  loadtest/local/run-scenarios.sh loadtest/thresholds/compose.json "$PWD/.compat/loadtest-out"
```

Each scenario prints its verdict and writes its report (`.compat/loadtest-out/listing.json`, ...); the script exits nonzero when one misses a threshold. Name scenarios after the output directory to run only those. Against a long-lived server (kind, the reference cluster), seeding again uploads nothing new: the content is deterministic, and `rustdrive sync` skips what matches.

**The resumable upload through the balancer.** The test starts the upload through `LOADTEST_URL`, runs the kill command while a chunk is streaming in, and finishes through the balancer once a node is back and the killed node's chunk lease (60 s) has lapsed. 64 MiB take two to three minutes:

```bash
cargo build --release -p rustdrive --tests
loadtest/local/cluster.sh -- bash -c '
  RUSTDRIVE_RESUMABLE_ENDPOINTS=$LOADTEST_URL RUSTDRIVE_RESUMABLE_TOKEN=$(cat "$LOADTEST_TOKEN_FILE") \
  RUSTDRIVE_RESUMABLE_KILL_CMD=$LOADTEST_KILL_CMD RUSTDRIVE_RESUMABLE_TEST_BYTES=67108864 \
  cargo test --release -p rustdrive --test resumable_5gb -- --ignored --nocapture'
```

Without `RUSTDRIVE_RESUMABLE_ENDPOINTS`, the test starts two nodes itself and kills the first, as the nightly workflow runs it (`RUSTDRIVE_TEST_DATABASE_URL`, `RUSTDRIVE_CONFORMANCE_ENDPOINT`).

**Tests of the tooling** (no server):

```bash
k6 run --quiet loadtest/k6/lib/report_test.js
k6 run --quiet -e LOADTEST_URL=http://unused -e LOADTEST_TOKEN=unused \
  -e LOADTEST_SEED=loadtest/k6/lib/testdata/seed-a.json \
  -e LOADTEST_TENANTS=loadtest/k6/lib/testdata/tenants.json loadtest/k6/lib/tenants_test.js
python3 -m unittest discover -s loadtest/k6/lib -p 'test_*.py'
python3 -m unittest discover -s loadtest/seed -p 'test_*.py'
```

## Configuration

| Variable | Used by | Meaning |
| --- | --- | --- |
| `LOADTEST_URL` | k6 | The base URL (a load balancer, a Service, one node) |
| `LOADTEST_TOKEN` or `LOADTEST_TOKEN_FILE` | k6, `seed.py` | A member's access token, or a file holding it |
| `LOADTEST_SEED` | k6 | The JSON `seed.py` wrote |
| `LOADTEST_THRESHOLDS` | k6 | The profile; `thresholds/compose.json` by default |
| `LOADTEST_PARTS` | k6 | How many k6 processes share the load (default 1). Each runs its share of the VUs; the aggregate download target is then checked by `merge_summaries.py` only |
| `LOADTEST_SUMMARY` | k6 | Where the report goes (default `summary.json`) |
| `LOADTEST_RUN_ID` | k6 | Prefix of the names `mixed.js` uploads (random by default) |
| `LOADTEST_TENANTS` | k6 | A JSON list of `{"token_file", "seed"}`, one per seeded organization (phase 8: one on each shard); virtual users take them in turn (`k6/lib/tenants.js`). Unset: the one member of `LOADTEST_TOKEN(_FILE)` with `LOADTEST_SEED` |
| `LOADTEST_RUSTDRIVE` | `seed.py` | The `rustdrive` binary (default `rustdrive` on `PATH`) |
| `RUSTDRIVE_RESUMABLE_ENDPOINTS` | `resumable_5gb.rs` | Comma-separated base URLs, or one load-balanced URL: the upload starts through the first and finishes through the last. Unset: two local nodes |
| `RUSTDRIVE_RESUMABLE_TOKEN` | `resumable_5gb.rs` | A member's access token for the endpoints |
| `RUSTDRIVE_RESUMABLE_KILL_CMD` | `resumable_5gb.rs` | Run with `sh -c` mid-chunk; kills or restarts the node serving the upload and exits 0. It sees `RUSTDRIVE_RESUMABLE_UPLOAD_ID` and `RUSTDRIVE_RESUMABLE_OFFSET`. In kind, for example `kubectl delete pod --grace-period=0 --force -l <the chart's API pod labels>` |
| `RUSTDRIVE_RESUMABLE_TEST_BYTES` | `resumable_5gb.rs` | The upload size (5 GiB by default; at least 10 MiB) |

Relative paths in the `LOADTEST_*` file variables are taken from the directory k6 runs in.

## Reports

Every scenario writes one JSON report:

```json
{
  "scenario": "download",
  "profile": "kind",
  "parts": 1,
  "duration_s": 180.4,
  "requests": 1260,
  "http_5xx": 0,
  "checks_failed": 0,
  "listing_pages": 0,
  "listing_p99_ms": null,
  "download_bytes": 16911433728,
  "download_mb_per_s": 93.744,
  "uploads": 0,
  "upload_p95_ms": null,
  "thresholds": {
    "download_mb_per_s": { "limit": 60, "value": 93.744, "ok": true },
    "max_5xx": { "limit": 0, "value": 0, "ok": true },
    "max_failed_checks": { "limit": 0, "value": 0, "ok": true }
  },
  "passed": true
}
```

A scenario checks only its own targets: `listing.js` the listing p99, `download.js` the download rate, `mixed.js` the listing p99 (the download rate is reported); all three the 5xx count and failed checks.

**Several k6 processes.** Download throughput is client-bound in small clusters, so in Kubernetes k6 runs as a Job with `parallelism` pods, each with `LOADTEST_PARTS` set to the pod count, and the reports are merged:

```bash
python3 loadtest/k6/lib/merge_summaries.py --thresholds loadtest/thresholds/kind.json \
  pod-*/summary.json > summary.json
```

It sums the counts and bytes, divides the bytes by the longest run, takes the highest per-pod listing p99 (percentiles do not add up), checks every target again and exits 1 when one fails.
