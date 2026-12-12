# Chaos tests

The chaos harness (`loadtest/chaos/`, phase 7 task 5.3) kills Rustdrive's processes and storage while traffic runs, then proves nothing was lost: no acknowledged upload, no webhook delivery, no audit chain entry. The nightly `scale.yml` workflow (task 5.4) runs it on a kind cluster with the reference topology; the exit gate runs it on the reference cluster (task 6.2). The load scenarios themselves are described in [`loadtest/README.md`](../../loadtest/README.md).

## What a run checks

While k6's mixed scenario (listings, downloads and small uploads) and the upload ledger run, the harness injects one fault after another, waiting for the cluster to recover and settle (`CHAOS_SETTLE_SECONDS`, 30) between them:

| Fault | How | Passes when |
| --- | --- | --- |
| `api` | `kubectl delete pod --grace-period=0 --force` on a random ready API pod | The Deployment has as many ready pods as before, none of them the deleted one, within `CHAOS_RECOVERY_SECONDS` (300) |
| `worker` | The same on a random worker pod | As above |
| `leader` | The same on the worker pod holding the `audit.writer` lock | Another worker holds the lock within `CHAOS_TAKEOVER_SECONDS` (30, decision S3), and the Deployment recovers |
| `rustfs` | The same on a random RustFS pod (`CHAOS_RUSTFS_SELECTOR`) | The StatefulSet's pod is back (a new UID under the same name) |
| `rollout` | `kubectl rollout restart` of the API Deployment | `kubectl rollout status` reports it complete within `CHAOS_RECOVERY_SECONDS` |
| `partition` | `docker pause` on a kind node container for `CHAOS_PARTITION_SECONDS` (45), then `docker unpause` | Every API and worker replica is ready again. The node runs a worker pod and no running dependency (Postgres, Vault, the test issuer, the chaos client; a completed setup Job's pod does not count); RustFS pods may share it. On kind the dependencies run on the control-plane node (`deploy/kind`), so every worker node qualifies |

The faults are `CHAOS_FAULTS` (default `api worker leader rustfs`; the nightly run adds `partition`). A fault may be named twice: the gate's run kills the `audit.writer` holder twice (`api worker leader rustfs leader partition`).

After the load ends, the run passes only if all five verdicts pass:

- **No lost uploads** (`ledger`). `ledger.py` uploads fresh random content as an admin into a folder of its own, one simple upload at a time, and appends each upload the server answered with **201** to `ledger.jsonl` with its SHA-256. Afterwards every entry is downloaded and compared. An entry that is gone or differs is a lost upload; an empty ledger fails too. A request that got no answer, or a 5xx, is retried under a new name, since a lost answer may hide a committed upload.
- **Exactly-once webhooks** (`webhooks`). A subscription of the ledger's owner to `file.created` in the ledger folder delivers to the phase-5 receiver (`tests/events/receiver.py`, which checks every signature with the documented example of [`docs/api/webhooks.md`](../api/webhooks.md)), running in the client pod behind the Service `rustdrive-p7-chaos-receiver`. `webhooks.py check` waits (`CHAOS_DELIVERY_TIMEOUT`, 900 s, enough for the retry schedule's first steps) until every ledger file was delivered, then requires: each file has one `webhook-id`, every arrival is logged as `succeeded` once in the delivery log, and the receiver refused nothing. Delivery is at-least-once with `webhook-id` as the idempotency key (design.md D6): a worker killed after the receiver answered and before it recorded the success sends the same `webhook-id` again, and receivers deduplicate on it. Such repeats are listed under `redelivered` and do not fail the run; the same effect under two `webhook-id`s (`split`) does.
- **Audit chains** (`audit`). `rustdrive admin audit verify --tenant <org>` passes for every tenant (listed from the catalog with `rustdrive admin tenant list`), run inside an API pod with its own configuration, so each chain is read on the shard that holds it.
- **Faults** (`faults`). Every injected fault passed as in the table, under the mixed load: a fault whose turn comes after the load ended (slow recoveries before it) is not injected and fails with `under_load: false`.
- **Error budget** (`budget`). Failed requests are at most 0.1% of requests. A failure is a 5xx answer or no answer at all: the client reaches the pods through a ClusterIP Service with no proxy in between, so a request a killed pod drops ends as a connection reset, never as a 5xx. The requests are k6's (k6 does not retry) plus the ledger's. k6's failures are its failed checks (every request checks its status; a download cut mid-body fails a second check, so the count errs high), and never fewer than its 5xx answers; the ledger's are its final 5xx and network failures, where an attempt that was retried counts neither as a request nor as a failure. `budget.json` lists the parts (`http_5xx`, `k6_failed_checks`, `ledger_network_failures`).

### Rolling restart

`run.sh restart` (task 1.7) runs k6's mixed scenario alone for `CHAOS_RESTART_LOAD` (`4m`, the profile's load otherwise) and, after `CHAOS_WARMUP_SECONDS` and only while that load still runs, the `rollout` fault: `kubectl rollout restart` of the API Deployment, waiting for `kubectl rollout status` within `CHAOS_RECOVERY_SECONDS`; a `load-outlasted-rollout` event records whether the load still ran once the rollout completed. The chart rolls one pod at a time; each old pod sleeps in `preStop` while its endpoints are removed, then answers `/readyz` 503 on the metrics port and drains (decision S10). The run passes only when the rollout completed under load and k6 saw **no failed request at all**: no 5xx and no failed check. A request a stopping pod drops ends as a connection reset (status 0, no proxy in between), never as a 5xx, and fails its status check, so a broken drain fails the run; `restart/restart.json` lists both counts. The `rollout` fault can join `CHAOS_FAULTS` of a chaos run as well, where only the error budget applies.

### Finding the `audit.writer` holder

The holder is not stored anywhere (decision S2). `leader.py` asks two sources: the metric `rustdrive_singleton_held{task="audit.writer"}` on each worker's metrics port (read through the API server's pod proxy), once W2-METRICS exposes it; and the lock itself. The audit writer takes its advisory lock (namespace `0x5244_0001`, key the FNV-1a hash of `audit.writer`, as `crates/adapters/postgres/src/singleton.rs` computes it) for each tick only, a few milliseconds per second. So a read-only `DO` block samples `pg_locks` every 10 ms until a session holds it and reports that session's `client_addr` (a pod IP) and `application_name` (the local harness's node name). Both sources are read-only. `pg_stat_activity` shows another session's address only to the same role, a superuser or a member of `pg_read_all_stats`: when the audit writer connects with its own role (`database.audit_url`), give the role in `CHAOS_DATABASE_SECRET` `pg_read_all_stats`.

## Layout

| Path | What |
| --- | --- |
| `run.sh` | The harness on a Kubernetes cluster: `up`, `scenario NAME`, `chaos`, `restart`, `upgrade`, `down` |
| `kube.sh` | The faults (pod deletions, node pause, holder lookup, rolling restart, `helm upgrade`), sourced by `run.sh` |
| `local.sh` | The harness against processes on one machine |
| `lib.sh` | Logging, polling and the fault timeline, shared by both |
| `client.sh` | The client pod as the scripts drive it (settings, the ledger and mixed load, the checks after it), sourced by `run.sh` and the phase-8 scenarios |
| `shard_down.sh`, `move_under_load.sh` | The phase-8 scenarios ([below](#phase-8-shards)) |
| `in_pod.sh` | What runs inside the client pod: k6 processes, the ledger and the probe, detached from `kubectl exec` |
| `client.yaml` | The client pod (tools, the webhook receiver, `psql`) and the receiver's Service |
| `values.yaml` | Helm values for a chaos run, over the chart's `ci/reference.yaml` |
| `ledger.py`, `webhooks.py`, `leader.py`, `probe.py`, `verdict.py` | The ledger, the exactly-once check, the holder lookup, the shard_down probe, the verdicts and the report |
| `receiver_pod.py` | Serves `tests/events/receiver.py` on every interface |
| `common.py` | The HTTP client the tools share (standard library only) |
| `test_*.py`, `stub_server.py`, `fake_kube.py` | Unit tests, an API stub and a fake `kubectl`/`docker` |

## Run it on a cluster

The cluster runs the chart with a control-plane node the client pod may run on. On kind, start the dependencies without the chart (`KIND_INSTALL=0 scripts/kind_up.sh`), then install it with the chaos values and the test issuer's address, as `scale.yml` does:

```bash
. .compat/kind/env    # KUBECONFIG and RUSTDRIVE_KIND_ISSUER
kubectl -n rustdrive create secret generic rustdrive-p7-chaos --from-literal=pyloros_client_secret=any
helm install rustdrive deploy/helm/rustdrive -n rustdrive -f deploy/helm/rustdrive/ci/reference.yaml \
  -f deploy/kind/helm/values.yaml -f loadtest/chaos/values.yaml \
  --set-string config.identity.issuer="$RUSTDRIVE_KIND_ISSUER" \
  --set-string config.authz.pyloros.url="$RUSTDRIVE_KIND_ISSUER" --wait
```

`values.yaml` turns on the egress guard's development overrides (the receiver is a plain-HTTP ClusterIP Service), lets the test issuer answer the role read in place of Pyloros (hence its URL as `authz.pyloros.url`), and reads `authz.pyloros.client_secret` from the Secret `rustdrive-p7-chaos` (key `pyloros_client_secret`, any value). These are test settings: never deploy them.

```bash
export CHAOS_TOKEN_FILE=.compat/kind/token CHAOS_ADMIN_TOKEN_FILE=.compat/kind/admin-token
export CHAOS_K6=.compat/tools/bin/k6            # scripts/fetch_ops_tools.sh k6 (linux-amd64)
export CHAOS_RUSTDRIVE=.compat/scale/rustdrive  # the image's /usr/local/bin/rustdrive
loadtest/chaos/run.sh up                # client pod, tools, seed
loadtest/chaos/run.sh scenario listing  # optional: a k6 scenario with the profile's thresholds
loadtest/chaos/run.sh chaos
loadtest/chaos/run.sh restart        # optional: a rolling restart of the API under load
CHAOS_UPGRADE_TAG=dev-upgrade loadtest/chaos/run.sh upgrade  # optional: helm upgrade under half the load
loadtest/chaos/run.sh down
```

`CHAOS_K6` and `CHAOS_RUSTDRIVE` are Linux binaries for the client pod (a `python:slim` image), not for the machine running the harness. The tokens are a member's and an admin's of one organization; on kind, `scripts/kind_up.sh` writes them for the test issuer. The seed runs the CLI against the api Service over plain HTTP (there is no TLS inside the cluster), which the CLI refuses for anything but a loopback address unless the host is listed in `RUSTDRIVE_INSECURE_HTTP_HOSTS`; `seed.py --insecure-http` lists the `--server` host alone ([authentication.md](../authentication.md)).

| Variable | Default | Meaning |
| --- | --- | --- |
| `CHAOS_NAMESPACE`, `CHAOS_RELEASE` | `rustdrive`, `rustdrive` | Where the chart runs; pods are found by the chart's labels |
| `CHAOS_API_URL` | `http://<release>-api:8080` | The API as the client pod reaches it |
| `CHAOS_PROFILE` | `loadtest/thresholds/kind.json` | The load profile and thresholds |
| `CHAOS_PARTS` | `2` | k6 processes sharing the load |
| `CHAOS_FAULTS` | `api worker leader rustfs` | The faults, in order |
| `CHAOS_RESTART_LOAD` | `4m` | How long `run.sh restart` runs the mixed scenario |
| `CHAOS_RUSTFS_SELECTOR` | `app.kubernetes.io/name=rustfs` | RustFS pods |
| `CHAOS_DATABASE_SECRET`, `CHAOS_DATABASE_KEY` | `rustdrive-database`, `url` | The Secret the `psql` container connects with |
| `CHAOS_WARMUP_SECONDS` | `60` | Load before the first fault |
| `CHAOS_SETTLE_SECONDS` | `30` | Pause after each fault |
| `CHAOS_RECOVERY_SECONDS` | `300` | How long a fault may take to recover |
| `CHAOS_TAKEOVER_SECONDS` | `30` | How long the `audit.writer` lock may stay unheld |
| `CHAOS_LEADER_SEARCH_SECONDS` | `120` | How long to look for the holder before the `leader` fault |
| `CHAOS_PARTITION_SECONDS` | `45` | How long a node stays paused (longer than the lock session's keepalive timeout, about 20 s) |
| `CHAOS_DELIVERY_TIMEOUT` | `900` | How long to wait for webhook deliveries |
| `CHAOS_OUT` | `.compat/chaos-out` | The reports |

## Run it locally

`local.sh` runs the same ledger, webhook, audit and budget checks against two `api,worker` processes on this machine, with `SIGKILL` and a restart standing in for a pod deletion: it kills node `chaos-a`, then the node holding `audit.writer` (found through `pg_locks` and each node's `application_name`). It needs no cluster and no k6, never touches the shared compose stack (no RustFS kill, no partition) and takes about two minutes:

```bash
cargo build -p rustdrive --bin rustdrive --example test_issuer
CHAOS_ADMIN_DATABASE_URL=postgres://rustdrive:rustdrive@127.0.0.1:25432/rustdrive \
CHAOS_BLOB_ENDPOINT=http://127.0.0.1:29000 loadtest/chaos/local.sh
```

The database URL must allow `CREATE DATABASE`: the run creates `rustdrive_chaos_<pid>` and drops it at the end. The S3 store needs the access key `rustdrive` and the secret `rustdrive-dev-secret` (the compose stack's). Reports go to `.compat/chaos-local/`.

The tools' unit tests need no server:

```bash
python3 -m unittest discover -s loadtest/chaos -p 'test_*.py'
```

## Phase 8: shards

Since phase 8 the kind cluster runs two shards (s0 with the catalog, s1; [scaling.md](scaling.md#on-kind)) with one organization pre-placed on each. With `CHAOS_TOKEN_FILE_S1` (a member's token of the s1 organization; `kind_up.sh` writes `token-s1`), `run.sh up` seeds both organizations (the s1 one with two large files instead of six) and writes the tenant lists k6 takes (`LOADTEST_TENANTS`, [`loadtest/k6/lib/tenants.js`](../../loadtest/k6/lib/tenants.js)): `tenants.json` for both, `tenants-s0.json` for s0's alone. Virtual users then take the tenants in turn. Two scenarios run on it (task 8.3, W2-SCALE):

| Scenario | What happens | Passes when |
| --- | --- | --- |
| `shard_down.sh` | The mixed scenario runs as the s0 organization's member for `CHAOS_SHARD_DOWN_LOAD` (`5m`) while `probe.py` reads (`GET /v1/drives`) as the s1 organization's member every 250 ms. After `CHAOS_WARMUP_SECONDS`, s1's StatefulSet (`CHAOS_S1_STATEFULSET`, `postgres-s1`) is scaled to zero and its pod force-deleted; it stays down `CHAOS_SHARD_DOWN_SECONDS` (45) and is scaled back; the probe runs on `CHAOS_SHARD_WATCH_SECONDS` (45) after the pod is ready | The s0 tenant's 5xx answers and unanswered requests stay within 0.1% of its requests; the s1 tenant gets 503 `shard_unavailable` within **3.5 s** of the shard going down (a pod's first request waits out the shard pool's 3 s acquire timeout, T23, plus request overhead) (counted from the sending of the first probe answered after the kubectl call that did not succeed, since the calls that stop the shard take a moment; `stopped_after_s` reports that offset, which must stay within **2 s** so a shard slow to die cannot hide time from the limit); every probe answer from the kubectl call on is a 200 or a retryable 503 (`shard_unavailable` or `unavailable`), also between the shard's return and the first success: a 404, 403, 500 or no answer fails, since a down shard must never look like a denial or an allow; its first success comes within **30 s** of the shard's pod turning Ready (the Ready condition's `lastTransitionTime`), and the last probe answer is a success |
| `move_under_load.sh` | The upload ledger and a webhook subscription run in the s0 organization (`CHAOS_MOVE_ORG`, by default `RUSTDRIVE_KIND_ORG`), and the mixed scenario over both organizations for `CHAOS_MOVE_LOAD` (`6m`). After `CHAOS_WARMUP_SECONDS`, `rustdrive admin tenant move --org <org> --to s1 --mode fenced` (`CHAOS_MOVE_TO`) runs in a worker pod: fenced even though both kind shards meet the [online prerequisites](scaling.md), so this scenario keeps measuring the phase-8 fenced move | The move exits 0 and `move-status` reaches `cleanup_pending`; every acknowledged ledger upload downloads with its SHA-256; every ledger upload reaches the webhook receiver once per `webhook-id`; `audit verify` passes for every organization on its shard; the error budget holds. The fenced time is reported twice: from `move-status` (fence to cut-over, `fenced_s`) and as the ledger saw it (first to last `tenant_moving`, `client_fenced_s`, with the count of fenced answers) |

While a move fences an organization, its writes get 503 `tenant_moving` with `Retry-After` ([conventions](../api/conventions.md#retryable-503s)). The refused write did nothing, so k6 (`loadtest/k6/lib/api.js`) and the ledger (every 0.5 s) send it again after the pause, for up to 330 s (past `move.max_fenced_seconds`): k6 counts those answers in `http_fenced` rather than `http_5xx`, and the ledger counts them as retried (excluded from the budget) and as `fenced`. A `tenant_moving` that outlasts the wait is a final 5xx.

Each scenario writes its directory under `CHAOS_OUT`: `shard_down/` (`shard-down-report.json`, `shard-down.json` with `detected_s`, `recovered_s` and any unexpected probe answers, `probe.jsonl`, `mixed.json`, the timeline) and `move_under_load/` (`move-report.json`, `move.json`, `move.txt`, `move-status.txt`, `placement.txt`, and the ledger, webhook, audit and budget verdicts with their inputs). Each script exits nonzero when its scenario failed.

## Phase 9: online moves

Since phase 9 the two kind shard servers are logical-replication peers ([scaling.md](scaling.md#on-kind), task 8.2), so tenants move online ([online moves](sharding/online-moves.md)). Four scenarios run on the same cluster after `run.sh up` (task 8.3, W2-SCALE; design L20). A tenant cannot move back onto a shard it left within `move.source_retention_hours`, so every scenario but the first moves an organization of its own, one the test issuer mints tokens for and nothing else places: `<RUSTDRIVE_KIND_ORG>-p9a`, `-p9b`, `-p9c` ([`test-issuer.yaml`](../../deploy/kind/test-issuer.yaml)). The scenario places it (`rustdrive admin tenant place`), activates it with a first request and uploads into it for `CHAOS_ORG_SEED_SECONDS` (15), keeping a ledger of what was acknowledged. The shared pieces are in [`online.sh`](../../loadtest/chaos/online.sh): SQL in the shard server pods (`postgres-0` with the catalog database `rustdrive_catalog`, `postgres-s1-0`), the move started in a worker pod, the move's step timeline polled from the catalog every 50 ms, and the replication objects of both shards.

| Scenario | What happens | Passes when |
| --- | --- | --- |
| `online_move_under_load.sh` | As `move_under_load.sh`, but `--mode online`: a change-feed start cursor is taken first (`cursor.py start`), then the ledger, the webhook subscription and the mixed scenario over both organizations for `CHAOS_MOVE_LOAD` (`6m`); after `CHAOS_WARMUP_SECONDS` the s0 organization (`CHAOS_MOVE_ORG`) moves online to the other shard (`CHAOS_MOVE_TO`) | The move exits 0 and cuts over in online mode; its fence attempts that got the gate lock (from entering `fencing` to leaving the fenced steps, read from the step timeline; an attempt without the lock never fenced the tenant, and the mover records no fenced time for it) have a p99 within the kind threshold, **4 s** (`CHAOS_FENCE_LIMIT_S`), below `move.online.max_fence_seconds` (5 s), the cap at which a move unfences, so a slower fence can fail it (fences that cut over took 1.8 to 3.0 s on kind; the reference cluster's target is 2 s); no attempt ran out of that cap (unfenced from `draining`, `final_sync` or `verifying`); at most `CHAOS_MAX_LOCK_FAILURES` (2, what the default `move.online.max_fence_attempts` of 3 allows) attempts found the gate lock not granted (back to `catching_up` from `fencing` alone), although `values.yaml` allows 20 for the mover kills; the last attempt cut over; no ledger upload was refused with `tenant_moving` for longer than the threshold plus the ledger's 0.5 s retry pause (`fenced_window_max`: an upload's first to last fenced answer plus the pause before the attempt that got through, the fence as the client saw it; that attempt's own latency after the cut-over is the error budget's and k6's concern); no lost upload; webhooks exactly once; the cursor taken before the move pages through every ledger upload exactly once after it, with no 400 or 410 (`cursor.py check`); `audit verify` for every organization; the error budget; no replication object left |
| `subscriber_kill.sh` | `-p9a` (`CHAOS_SUBSCRIBER_ORG`) on s0 moves online to s1. Once the move syncs (`syncing` or `catching_up`, within `CHAOS_SYNC_WAIT_SECONDS`, 900), s1's server, the subscriber, crashes in place: `kill -QUIT 1` in its `postgres` container, an immediate shutdown with no checkpoint (crash recovery at the next start), and the kubelet restarts the container in the same pod on the same volume. The pod is not force-deleted: the StatefulSet could start its replacement on the volume while the old container still stops, two servers on one data directory | The kill landed mid-sync and the server came back (its container's restart count rose and the pod is ready) within `CHAOS_RECOVERY_SECONDS`; the move rests within `CHAOS_MOVE_TIMEOUT` (1800 s), cut over or aborted, and the catalog places the tenant on s1 or s0 accordingly; every ledger upload downloads intact; no replication object left; `audit verify` for every organization |
| `mover_kill_online.sh` | `-p9b` (`CHAOS_MOVER_ORG`) on s0 moves online to s1. For each step of `CHAOS_KILL_STEPS` (every online step, `preparing` to `post_verifying`), in the order the move reaches them: a stepper, started before the move, holds the move's catalog row (`SELECT … FOR UPDATE`) while a node holds the move's lease and lets that node's records through one at a time, so even a step that lasts milliseconds is seen (it leaves the row free while no lease is live, since claims skip a locked row); once a node waits on the row in the step, the stepper keeps the row, so that node stalls at its next record of the move and dies in the step, not after it; the pod running the move, named by the lease owner the stepper saw (the worker running the CLI, or the worker whose `tenants.mover` lease owner names it; the stepper stops a move only under a live lease), is force-deleted; once its catalog connections are gone, the statement it left waiting on the row is terminated (as its dead connection would be) and the stepper goes on, until every step was killed in or `CHAOS_KILL_WAIT_SECONDS` (2400) ran out | The mover was killed in every step asked for, and each time another node took the move over within `CHAOS_RESUME_SECONDS` (300; the lease is 60 s); the move cut over onto s1; every ledger upload downloads intact; no replication object left; `audit verify` for every organization. Each kill under the fence costs a fence attempt, so [`values.yaml`](../../loadtest/chaos/values.yaml) sets `move.online.max_fence_attempts` to its maximum, 20 |
| `slot_over_limit.sh` | s1's server restarts with `max_slot_wal_keep_size = CHAOS_SLOT_KEEP` (`256MB`; a server argument in its StatefulSet, which `ALTER SYSTEM` cannot override). `-p9c` (`CHAOS_SLOT_ORG`) on s1 moves online to s0 with `--force`. Once it syncs (within `CHAOS_SYNC_WAIT_SECONDS`), the subscription's workers on s0 are stopped (`SIGSTOP`) and s1 writes `CHAOS_WAL_ROWS` (100000) rows per round into a scratch table of its `postgres` database, sampling the move's slots (retained WAL, `wal_status`) and the size of `pg_wal` each round, until the move gives up or a slot is past its limit (`CHAOS_SLOT_SECONDS`, 600, at most); then the workers continue (`SIGCONT`) so the abort can drop the subscription. Afterwards the table is dropped and s1 restarts with its own limit, also when the scenario fails | The move aborted because its slots retained `move.online.max_retained_wal_fraction` of the limit, before any slot was `unreserved` or `lost`; the slots never retained the whole limit, which is what bounds the disk the move costs the source; `pg_wal` stayed within `max_slot_wal_keep_size` + `max_wal_size` (a sanity check only: on kind `max_wal_size`, 1 GB, dominates it; the report gives `pg_wal_growth_bytes` over the samples too); the tenant is still on s1 and every ledger upload downloads intact; no replication object left; `audit verify` for every organization |

**Zero replication objects.** After each scenario both shards must hold no publication, subscription or slot named after a move (`rd_move_…`), no table-sync slot (`pg_…_sync_…`), no subscription replication origin (`pg_…`) and no `move_replication` record. The check polls for up to `CHAOS_JANITOR_SECONDS` (660: the replication janitor's 10-minute period and a minute), so an object a teardown left is the janitor's to drop before the scenario fails; it returns as soon as both shards are clean, which a finished or aborted move normally leaves at once. The verdict (`verdict.py replication`) also fails when either shard did not answer or its answer lacks one of the five counts (publications, subscriptions, slots with the table-sync slots, origins, records), since an object that was never counted was never checked. Each scenario's `audit verify` verdict (`verdict.py audit --expect <org>`) also fails unless the organization it moved is among the tenants verified.

**Fence starvation.** Under the mixed load on kind, the tenant's write transactions held its gate for seconds, so a fence attempt's 3 waits of 500 ms for the gate lock ran out (8 of 9 attempts in one run, all 10 in another, all 20 in a third). Sampling the gate's holders every 100 ms showed only simple uploads: each held its transaction, and so the gate, for up to 3.7 s while it encrypted and staged the body, copied it to its blob key and checked it, and the next upload into the same folder waited on the folder's row lock behind it, so the gate was never free for 500 ms. Simple uploads now do that blob-store work with no transaction open (design L16), and `online_move_under_load.sh` keeps failing `lock_failures_within_budget` (more than 2 lock failures) so a new long gate holder shows up rather than hiding behind the raised budget. Emptying a large trash, deleting a large folder and purging a large expired tree now run in parts of at most 500 nodes, one transaction each (design L16, task 8.5), so a fence gets the gate between two parts.

**Table sync after a subscriber crash.** `subscriber_kill.sh` found that a crashed subscriber's table-sync workers stopped on the slots they had left on s0 (`replication slot "pg_<suboid>_sync_<relid>_<sysid>" already exists`), and the move aborted on that sync error. The mover now restarts such a sync (design L10): it releases and drops the stale slots of the unfinished tables, judges sync errors by its restarts (at most 5 counted ones), does not count a restart while the stopped worker's walsender still holds a slot, and aborts naming the table when a copied table's slot stays gone.

**What the kills prove on kind.** `mover_kill_online.sh` kills a real process in each step, but the stepper makes it die at the step's next catalog record (renewal or completion), which is the step's end for steps whose work is one statement. The deterministic per-step kills, at a step's first record and at the record that ends it, are `crates/bin/rustdrive/tests/tenant_move_online.rs` (task 3.1, the `online-move.yml` workflow). A step the move never reaches again after the stepper starts is reported in `missed` and fails the scenario.

Each scenario writes its directory under `CHAOS_OUT`: `online_move_under_load/` (`online-move-report.json`, `move.json` with the fence attempts (each with its fenced steps and `outcome`: `cut_over`, `lock_not_granted` or `unfenced`), `fence_p99_s`, `lock_failures` and `client_fence_window_s`, `steps.tsv`, `cursor.json`, `move.txt`, `move-status.txt`, the ledger, webhook, audit, budget and `replication.json` verdicts with their inputs), `subscriber_kill/` (`subscriber-kill-report.json`, `kill.json`, `final.json`, `steps.tsv`), `mover_kill_online/` (`mover-kill-report.json`, `kills.jsonl`, `stepper.log`, `final.json`, `steps.tsv`) and `slot_over_limit/` (`slot-over-limit-report.json`, `samples.jsonl`, `limits.json`, `final.json`, `steps.tsv`). Each also has `replication.tsv` (the last count per shard and kind), the organization's `ledger-verify.json` and `audit.tsv`. Each script exits nonzero when its scenario failed.

## Reports

`CHAOS_OUT` holds `chaos-report.json` (every verdict and `passed`), the verdicts (`ledger-verify.json`, `webhooks.json`, `audit.json`, `faults.json`, `budget.json`), the inputs they came from (`ledger.jsonl`, `ledger-stats.json`, `timeline.jsonl`, `audit.tsv` and `audit.txt`, `mixed.json` and each k6 process's report and log) and the k6 scenario reports of `run.sh scenario`; `run.sh restart` writes `restart/` (`restart.json`, its `mixed.json` and timeline) and exits nonzero when a request failed during the restart. `run.sh upgrade` does the same in `upgrade/` (`upgrade.json`) for `helm upgrade --reuse-values --set-string image.tag=$CHAOS_UPGRADE_TAG` under the mixed scenario at half its virtual users (task 4.4); its `rollout-upgrade` event also fails when the pre-upgrade migration Job's `Completed` event is missing or later than the first api pod of the new tag. The tag must name an image the nodes already have (`kind load docker-image`). `run.sh chaos` prints a summary and exits nonzero when the run failed:

```text
chaos run: FAILED
  ok   audit
  ok   budget
  ok   faults
  FAIL ledger
  ok   webhooks
```

## The nightly run

`.github/workflows/scale.yml` runs at 01:43 UTC and on demand (`faults` and `upload_bytes` inputs). It builds the runtime and test-tools images, starts kind with `KIND_INSTALL=0 scripts/kind_up.sh` (cluster `rustdrive-p7`), installs the chart as above, runs the API smoke test (`deploy/kind/smoke.sh`, which also checks the replica), the listing and download scenarios with the kind thresholds, a 1 GiB resumable upload that starts on one API pod, which is force-deleted mid-chunk, and finishes on another (`resumable_5gb.rs`: it starts through a `kubectl port-forward` to the pod it kills and finishes through a NodePort Service over the api pods on the control-plane node, since a port-forward is bound to one pod and kubectl ends it on its first forwarding error; the forward's log is `resumable-forward.log`), the rolling restart (`run.sh restart`), a `helm upgrade` to the same image under the tag `dev-upgrade` (`run.sh upgrade`), and the chaos run with all five faults. Every report is in the `scale-reports` artifact, and the step summary lists each step's outcome and the chaos verdicts, so a red run names the step that failed. The cluster is deleted at the end (`scripts/kind_down.sh`). The nightly cluster always runs the `postgres` authorization backend (`ci/reference.yaml`; kind has no Pyloros, and the `PYLOROS_READ_TOKEN` secret is not read), and the summary prints the backend read from the release.

Its `shards` job (phase 8) starts its own kind cluster the same way, runs the smoke test on both shards, `run.sh up` with both organizations, then `shard_down.sh` and `move_under_load.sh`; its reports are the `scale-reports-shards` artifact. Its `online` job (phase 9) does the same, then runs `online_move_under_load.sh`, `subscriber_kill.sh`, `mover_kill_online.sh` and `slot_over_limit.sh`; its reports are the `scale-reports-online` artifact. Each scenario step has its own timeout (35, 35, 50 and 30 minutes) with the scripts' waits capped below it in the step's environment (`CHAOS_MOVE_TIMEOUT`, `CHAOS_SYNC_WAIT_SECONDS`, `CHAOS_KILL_WAIT_SECONDS`, `CHAOS_SLOT_SECONDS`), so a hang fails its step rather than the job's 180 minutes, and the cluster state (pods, events, logs) is collected on a failed or cancelled run. The `suite` input runs one job alone (`phase7`, `phase8`, `phase9`); the nightly runs all three.

On pull requests that touch the harness, the same workflow runs only its `harness` job: the unit tests (the k6 report and tenant tests with the pinned k6 included) and `shellcheck`.

The kind numbers are a regression signal only (decision S18): the ROADMAP targets are measured on the reference cluster, whose reports go to `docs/ops/reference-runs/`.
