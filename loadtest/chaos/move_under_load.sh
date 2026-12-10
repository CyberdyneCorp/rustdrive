#!/usr/bin/env bash
# Phase 8 chaos scenario (task 8.3, W2-SCALE; docs/ops/chaos.md#phase-8-shards): a fenced tenant
# move under load.
#
# The move runs with `--mode fenced`: both kind shards meet the online prerequisites (phase 9,
# task 8.2), so `auto` would move online; the online move under load is its own scenario
# (phase 9, task 8.3).
#
#   loadtest/chaos/move_under_load.sh
#
# After `run.sh up` with CHAOS_TOKEN_FILE_S1 (both organizations seeded): the upload ledger and
# a webhook subscription run in the admin token's organization (CHAOS_MOVE_ORG, by default
# RUSTDRIVE_KIND_ORG: the one kind_up.sh placed on s0), and the mixed scenario runs over both
# organizations for CHAOS_MOVE_LOAD (6m). After CHAOS_WARMUP_SECONDS (60), `rustdrive admin
# tenant move --org CHAOS_MOVE_ORG --to CHAOS_MOVE_TO --mode fenced` (s1) runs in a worker pod.
# While the move fences the organization, its writes get 503 `tenant_moving`: k6 and the ledger
# send them again after the pause, so they count as retried, not as failures or lost uploads.
# Then:
#
# - every upload the ledger saw acknowledged downloads with the same SHA-256;
# - every ledger upload reached the webhook receiver exactly once per `webhook-id`;
# - `rustdrive admin audit verify` passes for every organization, on its shard;
# - 5xx answers and unanswered requests stay within 0.1% of requests (fenced retries excluded);
# - the move cut over; its fenced time (move-status) and the fence the ledger saw are reported.
#
# The report is CHAOS_OUT/move_under_load/move-report.json; the exit code says whether the
# scenario passed. run.sh lists the other settings.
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
org=${CHAOS_MOVE_ORG:-${RUSTDRIVE_KIND_ORG:-}}
to=${CHAOS_MOVE_TO:-s1}
out=$CHAOS_OUT/move_under_load

# admin POD ARGS...: `rustdrive admin ARGS` in POD's rustdrive container.
admin() {
  local pod=$1
  shift
  kc exec "$pod" -c rustdrive -- rustdrive admin "$@"
}

# move_tenant: the move in a worker pod, then its status and the organization's placement.
move_tenant() {
  local worker start status=0
  worker=$(chaos_live_pods "$(chaos_role worker)" | head -n 1 | cut -f1)
  [ -n "$worker" ] || chaos_fail "no ready worker pod"
  chaos_log "moving $org to $to in $worker"
  start=$(date +%s)
  admin "$worker" tenant move --org "$org" --to "$to" --mode fenced > "$out/move.txt" 2>&1 || status=$?
  chaos_log "the move exited $status after $(($(date +%s) - start)) s"
  echo "$status" > "$out/move-exit-code"
  admin "$worker" tenant move-status --org "$org" > "$out/move-status.txt" 2>&1 || true
  admin "$worker" tenant show --org "$org" > "$out/placement.txt" 2>&1 || true
  local ok=false
  [ "$status" -ne 0 ] || ok=true
  chaos_event tenant-move "$ok" org "$org" to "$to" took_s "$(($(date +%s) - start))" \
    under_load "$(in_client_done mixed && echo false || echo true)"
}

report() {
  local verdict=$chaos_dir/verdict.py
  cp "$CHAOS_OUT/mixed.json" "$CHAOS_OUT/ledger-stats.json" "$CHAOS_OUT/ledger-verify.json" \
    "$CHAOS_OUT/webhooks.json" "$CHAOS_OUT/audit.tsv" "$CHAOS_EVENTS" "$out/" 2> /dev/null || true
  python3 -I "$verdict" move --status "$out/move-status.txt" --exit-code "$(cat "$out/move-exit-code")" \
    --ledger-stats "$out/ledger-stats.json" --out "$out/move.json" || true
  python3 -I "$verdict" audit --results "$out/audit.tsv" --out "$out/audit.json" || true
  python3 -I "$verdict" timeline --events "$CHAOS_EVENTS" --out "$out/faults.json" || true
  python3 -I "$verdict" budget --k6 "$out/mixed.json" --ledger-stats "$out/ledger-stats.json" \
    --out "$out/budget.json" || true
  python3 -I "$verdict" report --out "$out/move-report.json" move="$out/move.json" \
    ledger="$out/ledger-verify.json" webhooks="$out/webhooks.json" audit="$out/audit.json" \
    faults="$out/faults.json" budget="$out/budget.json"
}

main() {
  [ -n "$org" ] || chaos_fail "set CHAOS_MOVE_ORG (or RUSTDRIVE_KIND_ORG): the admin token's organization"
  mkdir -p "$out"
  rm -f "$CHAOS_EVENTS" "$CHAOS_OUT/audit.txt" "$CHAOS_OUT/mixed.json" "$out/move-exit-code"
  chaos_until "${CHAOS_RECOVERY_SECONDS:-300}" chaos_cluster_recovered || chaos_fail "the release is not ready"
  in_client rm -f /work/out/mixed.json /work/out/ledger.jsonl /work/out/ledger.stop
  start_ledger
  start_mixed move_under_load ".load.mixed.duration = \"${CHAOS_MOVE_LOAD:-6m}\"" "$TENANTS_ALL"
  sleep "${CHAOS_WARMUP_SECONDS:-60}"
  in_client_done mixed && chaos_fail "the mixed load ended before the move"
  move_tenant
  stop_load
  verify
  report
}

main "$@"
