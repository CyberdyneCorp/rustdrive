#!/usr/bin/env bash
# The phase-7 exit gate on the reference cluster (tasks 6.1, 6.2 and 6.3; decision S18;
# docs/ops/reference-runs/README.md). Against the chart running on a Kubernetes cluster of 3 api
# and 2 worker nodes with the `pyloros` authorization backend, it runs, with the reference
# thresholds (loadtest/thresholds/reference.json):
#
#   1. the cluster facts: nodes (instance types, capacity), the release's values and image;
#   2. the listing and download scenarios (loadtest/chaos/run.sh), with every api pod's
#      rustdrive_download_bytes_total scraped before and after the download (per-node rates);
#   3. a 5 GiB resumable upload through the load-balanced API URL, with every api pod
#      force-deleted mid-chunk (crates/bin/rustdrive/tests/resumable_5gb.rs);
#   4. the chaos run (api, worker, the audit.writer holder twice, RustFS), while every worker's
#      rustdrive_singleton_held{task="audit.writer"} is sampled every 5 s;
#   5. the Playwright stack suite against the deployed web app (REFERENCE_WEB_URL);
#   6. the report (loadtest/reference/report.py summary): OUT/report.json, exit 1 on a miss. The
#      report also needs the operator's OUT/partition.txt (the node partition, see the README);
#      a run without it or without the web suite fails.
#
#   loadtest/reference/run.sh [--dry-run] OUT
#
# --dry-run checks the tools, the files and the settings, and prints every command without
# running any. Required (besides the chaos harness's CHAOS_TOKEN_FILE, CHAOS_ADMIN_TOKEN_FILE,
# CHAOS_K6, CHAOS_RUSTDRIVE): REFERENCE_API_URL, the API as this machine reaches it through the
# load balancer, and REFERENCE_WEB_URL, the web app. Optional: CHAOS_NAMESPACE and CHAOS_RELEASE
# (rustdrive), REFERENCE_K6_PARTS (6 k6 processes), REFERENCE_FAULTS ("api worker leader leader
# rustfs"; the kind-only `partition` pauses a Docker node, so on real hardware the node partition
# is the operator's step, see the README), REFERENCE_UPLOAD_BYTES (5368709120) and the stack
# suite's variables (web/tests/stack/env.ts). Needs kubectl, helm, jq, python3 and cargo (npx for the web suite).
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo_root=$(cd "$here/../.." && pwd)
dry=0
if [ "${1:-}" = --dry-run ]; then
  dry=1
  shift
fi
if [ "$#" -ne 1 ]; then
  awk 'NR > 1 && !/^#/ { exit } NR > 1' "$0" >&2
  exit 64
fi
mkdir -p "$1"
out=$(cd "$1" && pwd)
export CHAOS_NAMESPACE=${CHAOS_NAMESPACE:-rustdrive} CHAOS_RELEASE=${CHAOS_RELEASE:-rustdrive}
export CHAOS_PROFILE=$repo_root/loadtest/thresholds/reference.json CHAOS_OUT=$out
export CHAOS_PARTS=${REFERENCE_K6_PARTS:-6}
export CHAOS_FAULTS=${REFERENCE_FAULTS:-api worker leader leader rustfs}
chaos=$repo_root/loadtest/chaos/run.sh
api_pods="app.kubernetes.io/instance=$CHAOS_RELEASE,app.kubernetes.io/component=api"
worker_pods="app.kubernetes.io/instance=$CHAOS_RELEASE,app.kubernetes.io/component=worker"

log() { printf '[reference %s] %s\n' "$(date -u +%H:%M:%S)" "$*" >&2; }

# run COMMAND...: runs it, or only prints it in a dry run.
run() {
  printf '+ %s\n' "$*" >&2
  [ "$dry" = 1 ] || "$@"
}

kc() { kubectl -n "$CHAOS_NAMESPACE" "$@"; }

preflight() {
  local missing=() name
  for name in kubectl helm jq python3 cargo; do
    command -v "$name" > /dev/null || missing+=("$name (tool)")
  done
  for name in REFERENCE_API_URL REFERENCE_WEB_URL CHAOS_TOKEN_FILE CHAOS_ADMIN_TOKEN_FILE CHAOS_K6 CHAOS_RUSTDRIVE; do
    [ -n "${!name:-}" ] || missing+=("$name")
  done
  for name in "$chaos" "$CHAOS_PROFILE" "$here/report.py" "$repo_root/crates/bin/rustdrive/tests/resumable_5gb.rs"; do
    [ -e "$name" ] || missing+=("$name (file)")
  done
  [ "${#missing[@]}" -eq 0 ] && return
  log "missing: ${missing[*]}"
  [ "$dry" = 1 ] || exit 1
}

# facts: what the run ran on, and the topology and backend the targets need (decision S18).
facts() {
  log "cluster facts"
  if [ "$dry" = 1 ]; then
    run kubectl get nodes -o json
    run helm get values "$CHAOS_RELEASE" -n "$CHAOS_NAMESPACE" --all -o json
    return
  fi
  kubectl get nodes -o json > "$out/nodes.json"
  helm get values "$CHAOS_RELEASE" -n "$CHAOS_NAMESPACE" --all -o json > "$out/values.json"
  jq -e '.roles.api.replicas == 3 and .roles.worker.replicas == 2 and .config.authz.backend == "pyloros"' \
    "$out/values.json" > /dev/null || log "WARNING: not the reference topology (3 api, 2 worker, pyloros)"
}

# scrape DIR: every api pod's /metrics into DIR/<pod>.prom.
scrape() {
  local pod
  mkdir -p "$1"
  for pod in $(kc get pods -l "$api_pods" -o jsonpath='{.items[*].metadata.name}'); do
    kubectl get --raw "/api/v1/namespaces/$CHAOS_NAMESPACE/pods/$pod:${CHAOS_METRICS_PORT:-9464}/proxy/metrics" \
      > "$1/$pod.prom" 2> /dev/null || rm -f "$1/$pod.prom"
  done
}

scenarios() {
  local start
  run "$chaos" up
  run "$chaos" scenario listing || true
  [ "$dry" = 1 ] || scrape "$out/scrape-before"
  start=$(date +%s)
  run "$chaos" scenario download || true
  [ "$dry" = 1 ] && return
  scrape "$out/scrape-after"
  python3 -I "$here/report.py" node-rates --before "$out/scrape-before" --after "$out/scrape-after" \
    --seconds "$(($(date +%s) - start))" --out "$out/node-rates.json"
}

resumable() {
  local bytes=${REFERENCE_UPLOAD_BYTES:-5368709120} ok=false
  log "resumable upload of $bytes bytes across a restart of the api pods"
  run cargo build --locked --release -p rustdrive --test resumable_5gb
  if [ "$dry" = 1 ]; then
    printf '+ cargo test --release -p rustdrive --test resumable_5gb -- --ignored (to %s)\n' "${REFERENCE_API_URL:-unset}" >&2
    return
  fi
  RUSTDRIVE_RESUMABLE_ENDPOINTS=$REFERENCE_API_URL RUSTDRIVE_RESUMABLE_TOKEN=$(cat "$CHAOS_TOKEN_FILE") \
    RUSTDRIVE_RESUMABLE_TEST_BYTES=$bytes \
    RUSTDRIVE_RESUMABLE_KILL_CMD="kubectl -n $CHAOS_NAMESPACE delete pod -l $api_pods --grace-period=0 --force --wait=false" \
    cargo test --locked --release -p rustdrive --test resumable_5gb -- --ignored --exact \
    resumable_upload_finishes_on_another_node_after_a_kill --nocapture > "$out/resumable.log" 2>&1 && ok=true
  jq -n --argjson ok "$ok" --argjson bytes "$bytes" '{ok: $ok, bytes: $bytes}' > "$out/resumable.json"
}

# sample_holders: one line per 5 s with each worker pod's rustdrive_singleton_held{task="audit.writer"},
# until OUT/holders.stop exists.
sample_holders() {
  local pod held line
  while [ ! -e "$out/holders.stop" ]; do
    line=$(jq -nc --argjson at "$(date +%s)" '{at: $at, held: {}}')
    for pod in $(kc get pods -l "$worker_pods" -o jsonpath='{.items[*].metadata.name}'); do
      held=$(kubectl get --raw "/api/v1/namespaces/$CHAOS_NAMESPACE/pods/$pod:${CHAOS_METRICS_PORT:-9464}/proxy/metrics" 2> /dev/null |
        sed -n 's/^rustdrive_singleton_held{task="audit.writer"} //p') || held=
      [ -n "$held" ] && line=$(jq -c --arg pod "$pod" --argjson held "${held%.*}" '.held[$pod] = $held' <<< "$line")
    done
    echo "$line" >> "$out/holders.jsonl"
    sleep 5
  done
}

chaos_run() {
  local sampler
  run "$chaos" restart || true
  if [ "$dry" = 1 ]; then
    run "$chaos" chaos
    return
  fi
  rm -f "$out/holders.stop" "$out/holders.jsonl"
  sample_holders &
  sampler=$!
  "$chaos" chaos || true
  touch "$out/holders.stop"
  wait "$sampler" || true
  python3 -I "$here/report.py" holders --samples "$out/holders.jsonl" --out "$out/holders.json" || true
}

# web: the Playwright stack suite (upload, share, file request, publish) against the deployment.
web() {
  [ -n "${REFERENCE_WEB_URL:-}" ] || {
    log "REFERENCE_WEB_URL unset: the web suite (task 6.3) does not run and the report fails"
    return
  }
  local ok=false suite=(env RUSTDRIVE_WEB_URL="$REFERENCE_WEB_URL" RUSTDRIVE_API_URL="${REFERENCE_API_URL:-}"
    npx playwright test -c playwright.stack.config.ts)
  if [ "$dry" = 1 ]; then
    run "${suite[@]}"
    return
  fi
  (cd "$repo_root/web" && "${suite[@]}" > "$out/playwright.log" 2>&1) && ok=true
  jq -n --argjson ok "$ok" '{ok: $ok}' > "$out/playwright.json"
}

preflight
facts
scenarios
resumable
chaos_run
web
run "$chaos" down
if [ "$dry" = 1 ]; then
  log "dry run: nothing ran; the report would be $out/report.json"
  exit 0
fi
python3 -I "$here/report.py" summary --dir "$out" --out "$out/report.json"
