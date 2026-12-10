#!/usr/bin/env bash
# The chaos harness on a Kubernetes cluster running the Helm chart (task 5.3; docs/ops/chaos.md).
#
#   loadtest/chaos/run.sh up                 client pod, tools, seed (loadtest/seed/seed.py)
#   loadtest/chaos/run.sh scenario NAME      a k6 scenario (listing, download) with the profile
#   loadtest/chaos/run.sh chaos              mixed load + ledger + faults, then the verdicts
#   loadtest/chaos/run.sh restart            mixed load and a rolling restart of the API: no 5xx
#   loadtest/chaos/run.sh upgrade            half the mixed load and `helm upgrade` to
#                                            CHAOS_UPGRADE_TAG: no failed request, migration first
#   loadtest/chaos/run.sh down               removes the client pod and its Service
#
# `chaos` runs k6's mixed scenario and the upload ledger (ledger.py) in the client pod while it
# kills a random API pod, a random worker pod, the worker holding `audit.writer` and one RustFS
# pod (CHAOS_FAULTS; add `partition` to pause a kind node), one after the other. Then it checks:
# every upload the ledger saw acknowledged downloads with the same SHA-256; every ledger upload
# reached the webhook receiver exactly once per `webhook-id`; `rustdrive admin audit verify`
# passes for every tenant; 5xx answers and unanswered requests stay within 0.1% of requests
# (retried ledger attempts excluded).
# The report is CHAOS_OUT/chaos-report.json; the exit code says whether the run passed.
#
# Needs kubectl (pointing at the cluster), jq, python3, tar, and docker for `partition`.
# Required: CHAOS_TOKEN_FILE and CHAOS_ADMIN_TOKEN_FILE (a member's and an admin's token of one
# organization), CHAOS_K6 and CHAOS_RUSTDRIVE (linux binaries for the pod: k6 and rustdrive, the
# client CLI seed.py drives). Optional, with defaults: CHAOS_NAMESPACE (rustdrive), CHAOS_RELEASE
# (rustdrive), CHAOS_PROFILE (loadtest/thresholds/kind.json), CHAOS_PARTS (2 k6 processes),
# CHAOS_FAULTS ("api worker leader rustfs"), CHAOS_RUSTFS_SELECTOR
# (app.kubernetes.io/name=rustfs), CHAOS_DATABASE_SECRET (rustdrive-database) and
# CHAOS_DATABASE_KEY (url), CHAOS_OUT (.compat/chaos-out), CHAOS_WARMUP_SECONDS (60),
# CHAOS_SETTLE_SECONDS (30), CHAOS_DELIVERY_TIMEOUT (900); kube.sh lists the fault timings.
set -euo pipefail

chaos_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo_root=$(cd "$chaos_dir/../.." && pwd)
# shellcheck source=loadtest/chaos/lib.sh
. "$chaos_dir/lib.sh"
# shellcheck source=loadtest/chaos/kube.sh
. "$chaos_dir/kube.sh"

CHAOS_NAMESPACE=${CHAOS_NAMESPACE:-rustdrive}
CHAOS_RELEASE=${CHAOS_RELEASE:-rustdrive}
CHAOS_RUSTFS_SELECTOR=${CHAOS_RUSTFS_SELECTOR:-app.kubernetes.io/name=rustfs}
CHAOS_CLIENT=rustdrive-p7-chaos-client
CHAOS_OUT=${CHAOS_OUT:-$repo_root/.compat/chaos-out}
CHAOS_WORK=$(mktemp -d)
CHAOS_EVENTS=$CHAOS_OUT/timeline.jsonl
profile=${CHAOS_PROFILE:-$repo_root/loadtest/thresholds/kind.json}
parts=${CHAOS_PARTS:-2}
# The API as the client pod reaches it: the api role's Service, spread by kube-proxy.
api=${CHAOS_API_URL:-http://$CHAOS_RELEASE-api:8080}
receiver_target=http://rustdrive-p7-chaos-receiver:8080/rustdrive
mkdir -p "$CHAOS_OUT"

cleanup() {
  local status=$?
  chaos_resume_paused
  rm -rf "$CHAOS_WORK"
  exit "$status"
}
trap cleanup EXIT

in_client() {
  kc exec -i "$CHAOS_CLIENT" -c client -- "$@"
}

client_running() {
  in_client true 2> /dev/null
}

in_pod() {
  in_client bash /work/repo/loadtest/chaos/in_pod.sh "$@"
}

# stage: what the client pod needs, laid out as in_pod.sh expects.
stage() {
  local dir=$CHAOS_WORK/stage
  mkdir -p "$dir/repo/tests/events" "$dir/repo/docs/api" "$dir/repo/loadtest/thresholds" "$dir/bin" "$dir/out"
  cp -R "$repo_root/loadtest/chaos" "$repo_root/loadtest/k6" "$repo_root/loadtest/seed" "$dir/repo/loadtest/"
  cp "$profile" "$dir/repo/loadtest/thresholds/kind.json"
  cp "$repo_root/tests/events/receiver.py" "$dir/repo/tests/events/"
  cp "$repo_root/docs/api/webhooks.md" "$dir/repo/docs/api/"
  install -m 0755 "$CHAOS_K6" "$dir/bin/k6"
  install -m 0755 "$CHAOS_RUSTDRIVE" "$dir/bin/rustdrive"
  install -m 0600 "$CHAOS_TOKEN_FILE" "$dir/member.token"
  install -m 0600 "$CHAOS_ADMIN_TOKEN_FILE" "$dir/admin.token"
  find "$dir" -name __pycache__ -prune -exec rm -rf {} +
  echo "$dir"
}

up() {
  : "${CHAOS_TOKEN_FILE:?}" "${CHAOS_ADMIN_TOKEN_FILE:?}" "${CHAOS_K6:?}" "${CHAOS_RUSTDRIVE:?}"
  chaos_log "starting the client pod"
  sed -e "s/__DATABASE_SECRET__/${CHAOS_DATABASE_SECRET:-rustdrive-database}/" \
    -e "s/__DATABASE_KEY__/${CHAOS_DATABASE_KEY:-url}/" "$chaos_dir/client.yaml" | kc apply -f - > /dev/null
  # `kubectl exec` fails with `container not found` until the client container runs.
  chaos_until 300 client_running || chaos_fail "the client pod did not start"
  tar -C "$(stage)" -cf - . | in_client tar -xf - -C /work
  in_client touch /work/ready
  kc wait --for=condition=Ready "pod/$CHAOS_CLIENT" --timeout=120s > /dev/null
  chaos_log "seeding"
  # The api Service speaks plain HTTP inside the cluster (no TLS in kind): --insecure-http lets
  # the CLI send the token to that host alone (RUSTDRIVE_INSECURE_HTTP_HOSTS).
  in_client python3 -I /work/repo/loadtest/seed/seed.py --server "$api" --insecure-http --token-file /work/member.token \
    --rustdrive /work/bin/rustdrive --thresholds /work/repo/loadtest/thresholds/kind.json \
    --work /work/seed --out /work/out/seed.json
}

collect() {
  in_client tar -C /work/out -cf - . | tar -xf - -C "$CHAOS_OUT"
}

scenario() {
  local status=0
  chaos_log "scenario $1 ($parts k6 processes)"
  in_pod scenario "$1" "$api" "$parts" || status=$?
  collect
  cat "$CHAOS_OUT/$1.json"
  return "$status"
}

# in_client_done JOB: whether the detached job ended (polled: a missing file is no error).
in_client_done() {
  in_client test -f "/work/out/$1.done" 2> /dev/null
}

start_load() {
  local folder subscription
  folder=$(in_client python3 -I /work/repo/loadtest/chaos/ledger.py prepare --api "$api" \
    --token-file /work/admin.token --name "chaos-$(date -u +%Y%m%dT%H%M%S)")
  subscription=$(in_client python3 -I /work/repo/loadtest/chaos/webhooks.py setup --api "$api" \
    --token-file /work/admin.token --folder "$folder" --target "$receiver_target" \
    --receiver http://127.0.0.1:8080)
  echo "$subscription" > "$CHAOS_WORK/subscription"
  chaos_log "ledger folder $folder, webhook subscription $subscription"
  in_pod ledger "$api" "$folder"
  in_pod mixed "$api" "$parts"
}

# inject_faults: each fault runs under the mixed load; a fault the load no longer covers (slow
# recoveries ran past its end) is not injected and fails the timeline.
inject_faults() {
  local fault
  sleep "${CHAOS_WARMUP_SECONDS:-60}"
  for fault in ${CHAOS_FAULTS:-api worker leader rustfs}; do
    if in_client_done mixed; then
      chaos_log "fault: $fault skipped, the mixed load has ended"
      chaos_event "$fault" false under_load false
      continue
    fi
    chaos_log "fault: $fault"
    chaos_fault "$fault"
    chaos_settle
  done
}

stop_load() {
  chaos_log "waiting for the mixed scenario to end"
  chaos_until "${CHAOS_MIXED_TIMEOUT:-3600}" in_client_done mixed || chaos_log "the mixed scenario did not end"
  in_client touch /work/out/ledger.stop
  chaos_until 300 in_client_done ledger || chaos_log "the ledger did not stop"
}

# audit_results: `org_id<TAB>exit code` of `rustdrive admin audit verify` for every tenant, run in
# an API pod (the image's binary with the pod's configuration).
audit_results() {
  local pod tenant status
  pod=$(chaos_live_pods "$(chaos_role api)" | head -n 1 | cut -f1)
  # shellcheck disable=SC2016 # expanded by the psql container's shell
  kc exec "$CHAOS_CLIENT" -c psql -- sh -c 'psql "$DATABASE_URL" -XAtqc "SELECT org_id FROM tenants ORDER BY org_id"' |
    while read -r tenant; do
      status=0
      kc exec "$pod" -c rustdrive -- rustdrive admin audit verify --tenant "$tenant" >> "$CHAOS_OUT/audit.txt" 2>&1 || status=$?
      printf '%s\t%s\n' "$tenant" "$status"
    done
}

verify() {
  chaos_log "verifying the ledger"
  in_client python3 -I /work/repo/loadtest/chaos/ledger.py verify --api "$api" --token-file /work/admin.token \
    --ledger /work/out/ledger.jsonl --out /work/out/ledger-verify.json || true
  chaos_log "checking webhook deliveries"
  in_client python3 -I /work/repo/loadtest/chaos/webhooks.py check --api "$api" --token-file /work/admin.token \
    --subscription "$(cat "$CHAOS_WORK/subscription")" --receiver http://127.0.0.1:8080 \
    --ledger /work/out/ledger.jsonl --timeout "${CHAOS_DELIVERY_TIMEOUT:-900}" --out /work/out/webhooks.json || true
  collect
  chaos_log "verifying the audit chains"
  # A failed tenant query leaves audit.tsv empty or partial, which fails the audit verdict; the
  # report is still written.
  audit_results > "$CHAOS_OUT/audit.tsv" || chaos_log "listing or verifying the tenants failed"
}

report() {
  local verdict=$chaos_dir/verdict.py out=$CHAOS_OUT
  python3 -I "$verdict" audit --results "$out/audit.tsv" --out "$out/audit.json" || true
  python3 -I "$verdict" timeline --events "$CHAOS_EVENTS" --out "$out/faults.json" || true
  python3 -I "$verdict" budget --k6 "$out/mixed.json" --ledger-stats "$out/ledger-stats.json" \
    --out "$out/budget.json" || true
  python3 -I "$verdict" report --out "$out/chaos-report.json" ledger="$out/ledger-verify.json" \
    webhooks="$out/webhooks.json" audit="$out/audit.json" faults="$out/faults.json" budget="$out/budget.json"
}

chaos() {
  rm -f "$CHAOS_EVENTS" "$CHAOS_OUT/audit.txt"
  chaos_until "${CHAOS_RECOVERY_SECONDS:-300}" chaos_cluster_recovered || chaos_fail "the release is not ready"
  start_load
  inject_faults
  stop_load
  verify
  report
}

# fault_under_load FAULT: FAULT (rollout or upgrade), only while the mixed load runs, and a
# `load-outlasted-rollout` event saying whether the load still ran once the fault had completed
# (a slow rollout that restarts its last pods after k6 stopped proves nothing).
fault_under_load() {
  local event
  case $1 in
    rollout) event=rollout-api ;; # the names chaos_rollout and chaos_upgrade (kube.sh) emit
    *) event=rollout-$1 ;;
  esac
  if in_client_done mixed; then
    chaos_log "$1 skipped, the mixed load has ended"
    chaos_event "$event" false under_load false
    return
  fi
  chaos_fault "$1"
  if in_client_done mixed; then
    chaos_event load-outlasted-rollout false under_load false
  else
    chaos_event load-outlasted-rollout true under_load true
  fi
}

# under_mixed NAME FILTER FAULT: the mixed scenario alone for CHAOS_RESTART_LOAD (4m), with the
# profile passed through the jq FILTER, and FAULT injected while it runs; passes only without a
# single failed request (verdict.py restart, CHAOS_OUT/NAME/NAME.json).
under_mixed() {
  local name=$1 filter=$2 fault=$3 out=$CHAOS_OUT/$1 pod_profile=/work/out/$1-profile.json
  mkdir -p "$out"
  rm -f "$CHAOS_EVENTS"
  chaos_until "${CHAOS_RECOVERY_SECONDS:-300}" chaos_cluster_recovered || chaos_fail "the release is not ready"
  jq --arg load "${CHAOS_RESTART_LOAD:-4m}" ".load.mixed.duration = \$load | $filter" "$profile" |
    in_client sh -c "cat > $pod_profile"
  in_client env CHAOS_PROFILE="$pod_profile" bash /work/repo/loadtest/chaos/in_pod.sh mixed "$api" "$parts"
  sleep "${CHAOS_WARMUP_SECONDS:-60}"
  fault_under_load "$fault"
  chaos_log "waiting for the mixed scenario to end"
  chaos_until "${CHAOS_MIXED_TIMEOUT:-3600}" in_client_done mixed || chaos_log "the mixed scenario did not end"
  collect
  cp "$CHAOS_OUT/mixed.json" "$CHAOS_EVENTS" "$out/" 2> /dev/null || true
  python3 -I "$chaos_dir/verdict.py" restart --k6 "$out/mixed.json" --events "$CHAOS_EVENTS" \
    --out "$out/$name.json"
}

# restart: a rolling restart of the API Deployment under the profile's mixed load (task 1.7).
restart() {
  under_mixed restart . rollout
}

# The mixed load at half its virtual users (task 4.4: 50% of the kind profile).
HALF_LOAD='.load.mixed |= with_entries(if (.key | endswith("_vus")) then .value = ((.value / 2) | ceil) else . end)'

# upgrade: `helm upgrade` to CHAOS_UPGRADE_TAG (an image already loaded into the nodes) under
# half the profile's mixed load (task 4.4): no failed request, and the pre-upgrade migration Job
# completed before the first new api pod was created (kube.sh chaos_upgrade).
upgrade() {
  : "${CHAOS_UPGRADE_TAG:?set CHAOS_UPGRADE_TAG}"
  under_mixed upgrade "$HALF_LOAD" upgrade
}

down() {
  kc delete pod "$CHAOS_CLIENT" --ignore-not-found --wait=false > /dev/null
  kc delete service rustdrive-p7-chaos-receiver --ignore-not-found > /dev/null
}

case ${1:-} in
  up) up ;;
  scenario) scenario "${2:?scenario name}" ;;
  chaos) chaos ;;
  restart) restart ;;
  upgrade) upgrade ;;
  down) down ;;
  *)
    sed -n '2,11p' "$0" >&2
    exit 64
    ;;
esac
