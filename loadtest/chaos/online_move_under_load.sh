#!/usr/bin/env bash
# Phase 9 chaos scenario (task 8.3, W2-SCALE; docs/ops/chaos.md#phase-9-online-moves): an online
# tenant move under the mixed load.
#
#   loadtest/chaos/online_move_under_load.sh
#
# After `run.sh up` with CHAOS_TOKEN_FILE_S1 (both organizations seeded), as the phase-8
# move_under_load.sh but online: a start cursor of the change feed is taken (cursor.py), the
# upload ledger and a webhook subscription run in the admin token's organization (CHAOS_MOVE_ORG,
# by default RUSTDRIVE_KIND_ORG) and the mixed scenario over both organizations for
# CHAOS_MOVE_LOAD (6m). After CHAOS_WARMUP_SECONDS (60), `rustdrive admin tenant move --org
# CHAOS_MOVE_ORG --to <the other shard> --mode online` runs in a worker pod while the move's step
# timeline is polled from the catalog every 50 ms. Writes the short fence refuses (503
# `tenant_moving`) are retried by k6 and the ledger. Then:
#
# - the move exited 0 and cut over online; the p99 of its fence attempts (entering `fencing` to
#   leaving the fenced steps, from the timeline) is within the kind threshold (CHAOS_FENCE_LIMIT_S,
#   4 s, below move.online.max_fence_seconds, 5, the cap past which a move unfences); no attempt
#   ran out of that cap; at most CHAOS_MAX_LOCK_FAILURES (2: what the default
#   move.online.max_fence_attempts, 3, allows) found the gate lock not granted, although
#   values.yaml allows 20 for the mover kills; the last attempt cut over;
# - no ledger upload was refused with `tenant_moving` for longer than the threshold plus the
#   ledger's retry pause (0.5 s): the fence as the client saw it;
# - every upload the ledger saw acknowledged downloads with the same SHA-256;
# - every ledger upload reached the webhook receiver exactly once per `webhook-id`;
# - the cursor taken before the move pages through every ledger upload exactly once after it;
# - `rustdrive admin audit verify` passes for every organization, on its shard;
# - 5xx answers and unanswered requests stay within 0.1% of requests (fenced retries excluded);
# - neither shard holds a replication object of the move afterwards.
#
# The report is CHAOS_OUT/online_move_under_load/online-move-report.json; the exit code says
# whether the scenario passed. online.sh and run.sh list the other settings.
set -euo pipefail

chaos_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo_root=$(cd "$chaos_dir/../.." && pwd)
# shellcheck source=loadtest/chaos/lib.sh
. "$chaos_dir/lib.sh"
# shellcheck source=loadtest/chaos/kube.sh
. "$chaos_dir/kube.sh"
# shellcheck source=loadtest/chaos/client.sh
. "$chaos_dir/client.sh"
# shellcheck source=loadtest/chaos/online.sh
. "$chaos_dir/online.sh"

CHAOS_WORK=$(mktemp -d)
trap 'rm -rf "$CHAOS_WORK"' EXIT
org=${CHAOS_MOVE_ORG:-${RUSTDRIVE_KIND_ORG:-}}
out=$CHAOS_OUT/online_move_under_load

# move_online: the move in a worker pod with its timeline, then its status.
move_online() {
  local from to start status worker
  from=$(org_shard "$org")
  [ -n "$from" ] || chaos_fail "$org is not placed"
  to=${CHAOS_MOVE_TO:-$(other_shard "$from")}
  start=$(date +%s)
  start_move "$org" "$to" "$out"
  await_rest "$MOVE_ID" "${CHAOS_MOVE_TIMEOUT:-1800}" "$out/steps.tsv" || chaos_log "the move did not rest"
  wait "$MOVE_PID" || true
  status=$(cat "$out/move-exit-code" 2> /dev/null || echo 1)
  chaos_log "the move exited $status after $(($(date +%s) - start)) s"
  worker=$(chaos_live_pods "$(chaos_role worker)" | head -n 1 | cut -f1)
  kc exec "$worker" -c rustdrive -- rustdrive admin tenant move-status --org "$org" > "$out/move-status.txt" 2>&1 || true
  local ok=false
  [ "$status" -ne 0 ] || ok=true
  chaos_event tenant-move "$ok" org "$org" from "$from" to "$to" mode online \
    took_s "$(($(date +%s) - start))" under_load "$(in_client_done mixed && echo false || echo true)"
}

check_cursor() {
  chaos_log "checking the change cursor taken before the move"
  in_client python3 -I /work/repo/loadtest/chaos/cursor.py check --api "$api" --token-file /work/admin.token \
    --cursor /work/out/cursor.json --ledger /work/out/ledger.jsonl --out /work/out/cursor-check.json > /dev/null || true
  in_client cat /work/out/cursor-check.json > "$out/cursor.json" 2> /dev/null || echo '{"ok": false, "error": "no cursor verdict"}' > "$out/cursor.json"
}

report() {
  local verdict=$chaos_dir/verdict.py
  cp "$CHAOS_OUT/mixed.json" "$CHAOS_OUT/ledger-stats.json" "$CHAOS_OUT/ledger-verify.json" \
    "$CHAOS_OUT/webhooks.json" "$CHAOS_OUT/audit.tsv" "$CHAOS_EVENTS" "$out/" 2> /dev/null || true
  python3 -I "$verdict" online-move --status "$out/move-status.txt" \
    --exit-code "$(cat "$out/move-exit-code" 2> /dev/null || echo 1)" --timeline "$out/steps.tsv" \
    --ledger-stats "$out/ledger-stats.json" --fence-limit "${CHAOS_FENCE_LIMIT_S:-4}" \
    --max-lock-failures "${CHAOS_MAX_LOCK_FAILURES:-2}" --out "$out/move.json" || true
  python3 -I "$verdict" audit --results "$out/audit.tsv" --expect "$org" --out "$out/audit.json" || true
  python3 -I "$verdict" timeline --events "$CHAOS_EVENTS" --out "$out/faults.json" || true
  python3 -I "$verdict" budget --k6 "$out/mixed.json" --ledger-stats "$out/ledger-stats.json" \
    --out "$out/budget.json" || true
  python3 -I "$verdict" replication --objects "$out/replication.tsv" --out "$out/replication.json" || true
  python3 -I "$verdict" report --out "$out/online-move-report.json" move="$out/move.json" \
    ledger="$out/ledger-verify.json" webhooks="$out/webhooks.json" cursor="$out/cursor.json" \
    audit="$out/audit.json" faults="$out/faults.json" budget="$out/budget.json" \
    replication="$out/replication.json"
}

main() {
  [ -n "$org" ] || chaos_fail "set CHAOS_MOVE_ORG (or RUSTDRIVE_KIND_ORG): the admin token's organization"
  mkdir -p "$out"
  rm -f "$CHAOS_EVENTS" "$CHAOS_OUT/audit.txt" "$CHAOS_OUT/mixed.json" "$out/steps.tsv"
  chaos_until "${CHAOS_RECOVERY_SECONDS:-300}" chaos_cluster_recovered || chaos_fail "the release is not ready"
  in_client rm -f /work/out/mixed.json /work/out/ledger.jsonl /work/out/ledger.stop /work/out/cursor.json
  in_client python3 -I /work/repo/loadtest/chaos/cursor.py start --api "$api" --token-file /work/admin.token \
    --out /work/out/cursor.json
  start_ledger
  start_mixed online_move_under_load ".load.mixed.duration = \"${CHAOS_MOVE_LOAD:-6m}\"" "$TENANTS_ALL"
  sleep "${CHAOS_WARMUP_SECONDS:-60}"
  in_client_done mixed && chaos_fail "the mixed load ended before the move"
  move_online
  stop_load
  verify
  check_cursor
  await_no_replication_objects "$out/replication.tsv"
  report
}

main "$@"
