# Reference-cluster runs

The phase-7 exit gate (tasks 6.1, 6.2 and 6.3 of `openspec/changes/phase-7-scale-ops`) proves the
ROADMAP load targets on a **reference cluster**, not on a laptop or a CI runner (decision S18).
Each run's reports are committed here, one directory per run. The nightly kind job
(`.github/workflows/scale.yml`) runs the same scenarios with scaled thresholds as a regression
signal; it proves nothing about these targets.

**Status: no run yet.** The reference cluster has not been provisioned (open question 1 of the
phase-7 plan needs an owner and a budget). Until a run below passes, tasks 6.1, 6.2 and 6.3 stay
open and phase 7 is not marked done in `ROADMAP.md`.

## The targets

| Target | Limit | Where it is measured |
| --- | --- | --- |
| p99 folder listing | < 150 ms | `loadtest/k6/listing.js`, 50 VUs for 10 minutes, 1,000 children per folder, 100 per page |
| Aggregate encrypted download | ≥ 500 MB/s over the 3 API pods | `loadtest/k6/download.js`, 48 VUs for 10 minutes on 12 files of 1 GiB; per-pod rates from `rustdrive_download_bytes_total` |
| 5 GB resumable upload across a restart | 5 GiB, SHA-256 matches | `crates/bin/rustdrive/tests/resumable_5gb.rs` through the load balancer, every API pod force-deleted mid-chunk |
| No server errors under load | 0 5xx, 0 failed checks | every scenario |
| Chaos (ROADMAP security note) | zero lost uploads, exactly-once webhooks, `audit verify` passes for every tenant, error budget 0.1 % | `loadtest/chaos/run.sh chaos` with an API pod, a worker pod, the `audit.writer` holder twice and a RustFS pod killed, plus one node partition |
| One audit writer | `rustdrive_singleton_held{task="audit.writer"}` never sums above 1; every takeover < 30 s | sampled every 5 s on every worker during the chaos run |
| Web flows on the deployment | the Playwright stack suite passes (upload, share, file request, publish to the Rustdrive target) | `web/playwright.stack.config.ts` against the deployed web app |

The limits are `loadtest/thresholds/reference.json`; the load and seed sizes too.

## The cluster

Record the hardware in `docs/ops/scaling.md` and in each run's `nodes.json`. What the targets
assume:

- 3 nodes for the `api` role and 2 for `worker` (`deploy/helm/rustdrive/ci/reference.yaml`'s
  topology, with the real dependencies instead of the kind ones), one pod per node;
- a 4-node RustFS set on local NVMe;
- PostgreSQL sized for the pools of every node (`docs/ops/scaling.md`, "Connection poolers"), and
  measured first **without** a replica (`database.replica_url` unset), as the plan asks;
- 10 Gbit networking between the k6 client nodes, the load balancer, the API nodes and RustFS;
- Pyloros as the authorization backend (`authz.backend = "pyloros"`), so ReBAC latency is in the
  numbers (open question 5);
- k6 client nodes able to pull 500 MB/s: the download scenario runs as several k6 processes
  (`REFERENCE_K6_PARTS`, 6 by default) inside the client pod; give that pod a node of its own.

## Running it

`loadtest/reference/run.sh` drives everything against the installed chart, through the chaos
harness's client pod (`loadtest/chaos/run.sh`, see `docs/ops/chaos.md`):

```bash
scripts/fetch_ops_tools.sh k6 kubectl helm
export CHAOS_TOKEN_FILE=member.token CHAOS_ADMIN_TOKEN_FILE=admin.token  # one organization
export CHAOS_K6=.compat/tools/k6-v2.4.0/k6        # linux-amd64, for the client pod
export CHAOS_RUSTDRIVE=rustdrive                  # the image's /usr/local/bin/rustdrive
export REFERENCE_API_URL=https://drive.example.com          # through the load balancer
export REFERENCE_WEB_URL=https://drive.example.com          # the web suite (task 6.3)
loadtest/reference/run.sh --dry-run docs/ops/reference-runs/$(date -u +%Y-%m-%d)-$(git rev-parse --short HEAD)
loadtest/reference/run.sh docs/ops/reference-runs/$(date -u +%Y-%m-%d)-$(git rev-parse --short HEAD)
```

`--dry-run` checks the tools, files and variables and prints every command without running one.
The web suite reads its users from the variables of `web/tests/stack/env.ts`
(`RUSTDRIVE_DEV_*_EMAIL` and `_PASSWORD`, `RUSTDRIVE_PYLOROS_URL`), and its publish flow needs
the `sites` role with `hosts.sites` set.

**The node partition.** On kind the harness pauses a node container (`docker pause`); a real
node is not a container. During the chaos run, partition one node that runs a worker pod and no
dependency for 45 seconds (for example with a firewall rule dropping its traffic, or by detaching
its network interface), then restore it, and record the start, the end and the node in the run's
`partition.txt`. The holder samples cover the partition, so `holders.json` shows whether a second
writer appeared and how long the takeover took. The report fails without `partition.txt` (or a
passed `partition` fault in the chaos timeline, on kind): a run without the partition is not a
gate pass. The holder verdict fails closed too: on a sample in which no worker could be scraped,
on a run that never shows a holder, and on a gap without a holder at the start or the end of the
run as well as between two holders.

## What a run directory holds

| File | What |
| --- | --- |
| `nodes.json`, `values.json` | The nodes (instance types, capacity) and the release's values: the hardware and configuration of the run |
| `listing.json`, `download.json` | The k6 reports (`loadtest/README.md`, "Reports") with the reference thresholds |
| `scrape-before/`, `scrape-after/`, `node-rates.json` | Every API pod's metrics around the download scenario, and the per-pod download rates |
| `resumable.log`, `resumable.json` | The 5 GiB upload across the restart |
| `restart/` | The rolling restart of the API under the mixed load (task 1.7) |
| `chaos-report.json` and the chaos verdicts | `docs/ops/chaos.md`, "Reports" |
| `holders.jsonl`, `holders.json` | `audit.writer` holder samples and their verdict |
| `playwright.log`, `playwright.json` | The web suite (without `REFERENCE_WEB_URL` it does not run, and the report fails) |
| `partition.txt` | The operator's record of the node partition |
| `report.json` | Every verdict (`loadtest/reference/report.py summary`) and `passed` |

Commit the directory (without the bulky `*.log` files if they exceed a few MB; keep them as a CI
or release artifact instead) and link it from the phase-7 row of `ROADMAP.md`.

## Quota overhead

Storage quotas make every upload of an organization change one counter row. The load check of
the change `quotas-usage-metering` (task 3.9) keeps 200 uploads of 16 KiB in flight into one
organization, each virtual user in a folder of its own, with a plan table and without one, five
60-second runs each in alternating order on fresh databases. It compares the median of the runs'
p95 upload time (request to 201, the commit included) and fails when quotas add more than 10 %.

| Target | Limit | Where it is measured |
| --- | --- | --- |
| p95 upload time with quotas against without | at most 10 % more | `loadtest/local/quota-overhead.sh`, nightly (`nightly.yml`, job `quotas`) |

"Without" is an installation that configures no plan. It refuses nothing but still keeps the
counters, so this measures the enforcement, not the metering.

```bash
scripts/fetch_ops_tools.sh k6 && export PATH="$PWD/.compat/tools/bin:$PATH"
export LOADTEST_ADMIN_DATABASE_URL=postgres://rustdrive:rustdrive@127.0.0.1:25432/rustdrive
export LOADTEST_BLOB_ENDPOINT=http://127.0.0.1:29000
cargo build --release -p rustdrive --bin rustdrive --example test_issuer
loadtest/local/quota-overhead.sh docs/ops/reference-runs/quotas-$(date -u +%Y-%m-%d)-$(git rev-parse --short HEAD)
```

Commit the run's directory (or the nightly job's `quota-overhead` artifact) here: `report.json`
holds both medians, the overhead and the verdict.

## Deletion gate overhead

Before anything is deleted for good, Rustdrive checks that no [legal hold](../../retention.md) keeps it, and the database's triggers check every row again. The load check of the change `retention-legal-hold-worm` (task 2.6) deletes 100,001 nodes in parts of 500 and compares today's release with the schema and statements of the release before it.

| Target | Limit | Where it is measured |
| --- | --- | --- |
| Time to delete 100,000 nodes, no hold in the organization | at most 10 % more | `crates/adapters/postgres/tests/retention_cost.rs` |
| The same with a hold elsewhere in the organization, on a folder or on a user | at most 30 % more | the same |

Two trees are measured: 99,000 files with a version each, and folders only, whose deletion costs least and so shows the check most. The installations take turns part by part, so whatever else the machine does slows all of them alike; each of the five runs compares sums over the same 201 turns, and the limit is on the median of the runs.

Deleting a version makes the foreign key from `nodes.current_version_id` search every node of the organization, which without an index takes about 4 s per part of 500 files at this size, with or without the check. Migration 1408 adds that index; the installation of the release before gets it too, or it would hide what is measured.

```bash
export RUSTDRIVE_TEST_DATABASE_URL=postgres://rustdrive:rustdrive@127.0.0.1:25432/postgres   # a superuser
export RUSTDRIVE_REPORT=$PWD/report.json
cargo test --release -p rustdrive-postgres --test retention_cost -- --ignored --nocapture
```

It takes about 40 minutes and creates and drops its own databases.

## Thumbnail decoding

Thumbnails are decoded in a WebAssembly sandbox in the worker ([thumbnails.md](../../thumbnails.md)). Task 1.4 of the change `thumbnails-previews` measures the design's table in a container limited to 2 CPUs: decode, shrink to 512 px and encode, one thread, the default limits.

| Target | Limit | Where it is measured |
| --- | --- | --- |
| A 12 MP JPEG, the whole render | under 1 s | `crates/adapters/thumbnails-wasmtime/examples/thumbnail_bench.rs` |

```bash
cargo build --locked --release --target wasm32-unknown-unknown \
  --manifest-path crates/adapters/thumbnails-wasmtime/guest/Cargo.toml
export RUSTDRIVE_THUMBNAIL_MODULE=$PWD/crates/adapters/thumbnails-wasmtime/guest/target/wasm32-unknown-unknown/release/rustdrive_thumbnailer.wasm
cargo run --release -p rustdrive-thumbnails-wasmtime --example thumbnail_bench 5
```

The run's directory holds the command used to limit the container and the table it printed.

## Pictures for a model

The AI metadata pipeline sends a model a picture of at most 2,048 px made by the same sandbox ([thumbnails.md](../../thumbnails.md#the-larger-picture)). Task 1.4 of the change `ai-metadata-pipeline` measures it in the server image (distroless, the image the Coolify installation runs), limited to 2 CPUs and 2 GiB, with `thumbnail_bench 5 2048`. It has no limit of its own; the renders must stay well under the 10 s and 256 MiB of the decoder.

## Thumbnail load

Thumbnails are made on first view by a `thumbnail` job ([thumbnails.md](../../thumbnails.md)). Task 6.2 of the change `thumbnails-previews` checks what they cost everything else (design TH13): uploads must not slow down, and while a folder of photos fills in, no other kind of job may wait longer than without it.

| Target | Limit | Where it is measured |
| --- | --- | --- |
| p95 upload time with thumbnails on against off | at most 2 % more | `loadtest/local/thumbnail-load.sh uploads`: 200 concurrent uploads of 16 KiB files named `.jpg` (`loadtest/k6/quota_uploads.js`, `loadtest/thresholds/thumbnails.json`), 60 s per run, alternating, a fresh cluster and database each time; the median of the runs' p95 |
| Wait of every other job kind while a folder of 500 photos is opened | p95 not longer than without the folder | `loadtest/local/thumbnail-load.sh grid`: one `api,worker` node with clamd scanning file-request uploads and a webhook delivering every event; per round 500 distinct 12 MP JPEGs, then a "baseline" and a "grid" window in alternating order (`loadtest/local/thumbnail_grid.py`); the median over the rounds of each kind's p95 wait |

A job's wait is the time from its `run_at` to the claim of the attempt; `jobs` keeps no claim time, so the run adds a trigger to its throwaway database that records each claim (`loadtest_job_claims`). In both windows the driver makes about two small uploads a second (each a `file.created` delivery) and one 1 MiB file-request upload a second (a `virus_scan` job, then a delivery when the file is released). In the grid window it also opens the folder 5 s in: every tile asks for its thumbnail, six requests at a time, a pending tile again after 1, 2, 4 and 8 s as the web grid does, and then every 8 s until all 500 pictures are there.

```bash
cargo build --locked --release --target wasm32-unknown-unknown \
  --manifest-path crates/adapters/thumbnails-wasmtime/guest/Cargo.toml
export RUSTDRIVE_THUMBNAIL_MODULE=$PWD/crates/adapters/thumbnails-wasmtime/guest/target/wasm32-unknown-unknown/release/rustdrive_thumbnailer.wasm
cargo build --release -p rustdrive --bin rustdrive --example test_issuer
scripts/fetch_ops_tools.sh k6 && export PATH="$PWD/.compat/tools/bin:$PATH"
export LOADTEST_ADMIN_DATABASE_URL=postgres://rustdrive:rustdrive@127.0.0.1:25432/rustdrive
export LOADTEST_BLOB_ENDPOINT=http://127.0.0.1:29000
export LOADTEST_CLAMD_ADDR=$(scripts/start_test_clamd.sh rustdrive-thumbnail-clamd 23310)
export LOADTEST_PHOTO=photo.jpg      # any JPEG; 500 copies are made, each with its own comment
run=docs/ops/reference-runs/thumbnails-load-$(date -u +%Y-%m-%d)-$(git rev-parse --short HEAD)
loadtest/local/thumbnail-load.sh uploads "$run/uploads" 6
loadtest/local/thumbnail-load.sh grid "$run/grid" 3
```

Each directory's `report.json` holds the verdict; `grid` also keeps every window's load and fill times, the waits per kind and the claims themselves (`claims-<round>.csv`).

## Runs

| Run | Commit | Where | Result |
| --- | --- | --- | --- |
| [Quota overhead, 16 December 2026](quotas-2026-12-16-c8006e04/report.json) | `c8006e04` | Nightly run 49709025039, GitHub-hosted runner | Passed. Median p95 2,154 ms with quotas and 2,249 ms without (-4.2 %, within the spread of the runs), no 5xx answer, no failed check |
| [Deletion gate overhead, 16 December 2026](retention-2026-12-16-ec2aad88/report.json) | `ec2aad88` | Laptop (Apple M2 Max, PostgreSQL 17.12 in Docker), shared with other work | Passed. Files: +2.1 % with no hold (runs from -4.4 to +3.2 %), +9.1 % with a held folder (+7.1 to +9.7 %), +16.7 % with a held user (+15.0 to +21.4 %). Folders only: +6.5 % (+5.5 to +9.2 %), +19.1 % (+15.2 to +21.1 %), +27.6 % (+25.9 to +30.4 %). The report shows no limit for the held user: it was added to the test after this run |
| [Thumbnail decoding, 18 December 2026](thumbnails-2026-12-18-f543cbf1/results.md) | `f543cbf1` | Laptop (Apple M2 Max, Docker limited to 2 CPUs and 2 GiB), shared with other work | Passed. 12 MP JPEG 0.16 s and 42 MiB; 48 MP 0.61 s and 166 MiB; a 48 MP progressive JPEG over the 256 MiB limit (`memory`); the 30,000 x 30,000 PNG bomb refused in under 1 ms. Not yet on an amd64 server |
| [Thumbnail load, 19 December 2026](thumbnails-load-2026-12-19-6ac14278/results.md) | `6ac14278` | Laptop (Apple M2 Max, PostgreSQL 17.12 and RustFS in Docker, clamd with the EICAR-only database), shared with other work | Passed. Uploads: median p95 3,742 ms on and 3,926 ms off (-4.7 %; runs from 2.1 to 4.6 s, so a 2 % cost is below what this machine resolves), no 5xx. 500 photos of 12 MP: all made in 66 s, 130 shown by the web grid at once; median p95 waits `virus_scan` 0.44 s with the folder against 0.73 s without, `webhook.deliver` 1.00 s against 1.00 s. A trial on the machine at load average 200 to 350 (not counted) held other jobs back up to 60 s |
| [Pictures for a model, 22 December 2026](ai-picture-2026-12-22-9cb6fab6/results.md) | `9cb6fab6` | Laptop (Apple M2 Max, server image limited to 2 CPUs and 2 GiB), very busy with other work (load average 140 to 199) | 12 MP JPEG 0.28 s and 51 MiB; 48 MP 0.88 s and 166 MiB; a 300 dpi A4 scan 0.24 s, 38 MiB and a 0.6 MB picture. Not yet on an amd64 server |

No phase-7 reference-cluster run yet.
