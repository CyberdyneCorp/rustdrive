#!/usr/bin/env bash
# Phase 8 chaos scenario (task 8.3, W2-SCALE; docs/ops/chaos.md#phase-8-shards): shard s1's
# PostgreSQL goes down under load and comes back.
#
#   loadtest/chaos/shard_down.sh
#
# After `run.sh up` with CHAOS_TOKEN_FILE_S1 (both organizations seeded): the mixed scenario
# runs as the s0 organization's member for CHAOS_SHARD_DOWN_LOAD (5m) while probe.py reads as
# the s1 organization's member every 250 ms. After CHAOS_WARMUP_SECONDS (60) the s1 StatefulSet
# is scaled to zero and its pod force-deleted (the server dies as on a crash), stays down for
# CHAOS_SHARD_DOWN_SECONDS (45), then is scaled back; the probe runs on for
# CHAOS_SHARD_WATCH_SECONDS (45) after the pod is ready. verdict.py shard-down then checks:
#
# - the s0 tenant's 5xx answers and unanswered requests stay within 0.1% of its requests;
# - the s1 tenant gets 503 `shard_unavailable` within 3.5 s of the shard going down (the 3 s acquire timeout plus request overhead), and nothing
#   but a 200 or a retryable 503 from then on (never a denial or a hang: authorization does not
#   fail open);
# - its reads succeed again within 30 s of the shard's pod turning Ready.
#
# The report is CHAOS_OUT/shard_down/shard-down-report.json; the exit code says whether the
# scenario passed. CHAOS_S1_STATEFULSET (postgres-s1) and CHAOS_S1_SELECTOR
# (app.kubernetes.io/name=postgres-s1) name the shard's server; run.sh lists the other settings.
set -euo pipefail

chaos_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo_root=$(cd "$chaos_dir/../.." && pwd)
# shellcheck source=loadtest/chaos/lib.sh
. "$chaos_dir/lib.sh"
# shellcheck source=loadtest/chaos/kube.sh
. "$chaos_dir/kube.sh"
# shellcheck source=loadtest/chaos/client.sh
. "$chaos_dir/client.sh"

CHAOS_WORK=$(mktemp -d)
trap 'rm -rf "$CHAOS_WORK"' EXIT
s1=${CHAOS_S1_STATEFULSET:-postgres-s1}
s1_selector=${CHAOS_S1_SELECTOR:-app.kubernetes.io/name=postgres-s1}
out=$CHAOS_OUT/shard_down

now() {
  python3 -c 'import time; print(f"{time.time():.3f}")'
}

s1_ready() {
  [ -n "$(chaos_live_pods "$s1_selector")" ]
}

s1_gone() {
  [ -z "$(kc get pods -l "$s1_selector" -o name)" ]
}

# stop_s1: scales the StatefulSet to zero and kills its pod at once; prints when it went down.
stop_s1() {
  local at
  at=$(now)
  chaos_log "stopping shard s1 ($s1)"
  kc scale statefulset "$s1" --replicas=0 > /dev/null
  kc delete pod -l "$s1_selector" --grace-period=0 --force --wait=false > /dev/null 2>&1 || true
  echo "$at"
}

# s1_ready_at: when s1's pod turned Ready (its condition's lastTransitionTime, whole seconds,
# so never later than the real moment); the current time if the cluster does not say.
s1_ready_at() {
  local at
  at=$(kc get pods -l "$s1_selector" -o json | jq -r 'first(.items[]
    | select(.metadata.deletionTimestamp == null) | .status.conditions[]?
    | select(.type == "Ready" and .status == "True") | .lastTransitionTime | fromdateiso8601) // empty')
  if [ -n "$at" ]; then echo "$at"; else now; fi
}

# start_s1: scales the StatefulSet back; prints when its pod was ready again.
start_s1() {
  chaos_log "starting shard s1 ($s1)"
  kc scale statefulset "$s1" --replicas=1 > /dev/null
  chaos_until "${CHAOS_RECOVERY_SECONDS:-300}" s1_ready || return 1
  s1_ready_at
}

wait_jobs() {
  in_client touch /work/out/probe.stop
  chaos_until 60 in_client_done probe || chaos_log "the probe did not stop"
  chaos_log "waiting for the mixed scenario to end"
  chaos_until "${CHAOS_MIXED_TIMEOUT:-3600}" in_client_done mixed || chaos_log "the mixed scenario did not end"
  collect
  cp "$CHAOS_OUT/mixed.json" "$CHAOS_OUT/probe.jsonl" "$CHAOS_EVENTS" "$out/" 2> /dev/null || true
}

report() {
  local verdict=$chaos_dir/verdict.py
  python3 -I "$verdict" shard-down --k6 "$out/mixed.json" --probe "$out/probe.jsonl" \
    --down-at "$1" --up-at "$2" --out "$out/shard-down.json" || true
  python3 -I "$verdict" timeline --events "$CHAOS_EVENTS" --out "$out/faults.json" || true
  python3 -I "$verdict" report --out "$out/shard-down-report.json" \
    shard_down="$out/shard-down.json" faults="$out/faults.json"
}

main() {
  local down_at up_at ok=true
  mkdir -p "$out"
  rm -f "$CHAOS_EVENTS" "$CHAOS_OUT/mixed.json" "$CHAOS_OUT/probe.jsonl"
  chaos_until "${CHAOS_RECOVERY_SECONDS:-300}" chaos_cluster_recovered || chaos_fail "the release is not ready"
  s1_ready || chaos_fail "shard s1 ($s1) is not ready"
  in_client rm -f /work/out/mixed.json
  start_mixed shard_down ".load.mixed.duration = \"${CHAOS_SHARD_DOWN_LOAD:-5m}\"" "$TENANTS_S0"
  in_pod probe "$api" member-s1.token
  sleep "${CHAOS_WARMUP_SECONDS:-60}"
  in_client_done mixed && chaos_fail "the mixed load ended before the fault"
  down_at=$(stop_s1)
  chaos_until 120 s1_gone || ok=false
  sleep "${CHAOS_SHARD_DOWN_SECONDS:-45}"
  up_at=$(start_s1) || { ok=false && up_at=$(now); }
  chaos_event shard-down "$ok" down_at "$down_at" up_at "$up_at" \
    under_load "$(in_client_done mixed && echo false || echo true)"
  sleep "${CHAOS_SHARD_WATCH_SECONDS:-45}"
  wait_jobs
  report "$down_at" "$up_at"
}

main "$@"
