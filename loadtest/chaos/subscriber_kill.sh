#!/usr/bin/env bash
# Phase 9 chaos scenario (task 8.3, W2-SCALE; docs/ops/chaos.md#phase-9-online-moves): the
# subscriber's PostgreSQL is killed while an online move syncs.
#
#   loadtest/chaos/subscriber_kill.sh
#
# After `run.sh up`: the organization `<RUSTDRIVE_KIND_ORG>-p9a` (CHAOS_SUBSCRIBER_ORG) is placed
# on shard s0 and gets CHAOS_ORG_SEED_SECONDS (15) of uploads (online.sh prepare_org); then it
# moves online to s1 from a worker pod. Once the move syncs (`syncing` or `catching_up`: the
# subscription copies or streams; waited for up to CHAOS_SYNC_WAIT_SECONDS, 900), the server of
# shard s1 (in CHAOS_S1_POD, postgres-s1-0: the destination, where the subscription lives) is
# crashed in place (online.sh crash_server: an immediate shutdown, then the kubelet restarts the
# container in the same pod on the same volume). Then:
#
# - the kill landed mid-sync and the server came back within CHAOS_RECOVERY_SECONDS (300);
# - the move rests within CHAOS_MOVE_TIMEOUT (1800 s): it resumed and cut over, or aborted, and
#   the catalog places the tenant on s1 or s0 accordingly;
# - every upload of the organization's ledger still downloads intact, wherever it lives;
# - neither shard holds a replication object within CHAOS_JANITOR_SECONDS (660, the replication
#   janitor's period and a minute);
# - `rustdrive admin audit verify` passes for every organization.
#
# The report is CHAOS_OUT/subscriber_kill/subscriber-kill-report.json; the exit code says
# whether the scenario passed.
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
org=${CHAOS_SUBSCRIBER_ORG:-$(chaos_org p9a)}
out=$CHAOS_OUT/subscriber_kill

# kill_subscriber: once the move syncs, crashes the destination's server in its pod (online.sh
# crash_server) and waits for its return; writes kill.json.
kill_subscriber() {
  local step=none back=false start
  if await_sync "$MOVE_ID" "$out/steps.tsv"; then
    step=$(tail -n 1 "$out/steps.tsv" | cut -f2)
  fi
  if [[ $step =~ ^(syncing|catching_up)$ ]]; then
    start=$(date +%s)
    chaos_log "the move is $step: killing the subscriber's server in $CHAOS_S1_POD"
    crash_server "$CHAOS_S1_POD" && back=true
    chaos_event kill-subscriber "$back" pod "$CHAOS_S1_POD" step "$step" recovered_s "$(($(date +%s) - start))"
  else
    chaos_log "the move was never seen syncing (last step: $step)"
  fi
  jq -n --arg step "$step" --argjson back "$back" '{killed_in: $step, back: $back}' > "$out/kill.json"
}

report() {
  local verdict=$chaos_dir/verdict.py
  python3 -I "$verdict" subscriber-kill --kill "$out/kill.json" --final "$out/final.json" --out "$out/kill-verdict.json" || true
  python3 -I "$verdict" replication --objects "$out/replication.tsv" --out "$out/replication.json" || true
  python3 -I "$verdict" report --out "$out/subscriber-kill-report.json" subscriber_kill="$out/kill-verdict.json" \
    ledger="$out/ledger-verify.json" replication="$out/replication.json" audit="$out/audit.json"
}

main() {
  mkdir -p "$out"
  rm -f "$CHAOS_EVENTS" "$out/steps.tsv"
  chaos_until "${CHAOS_RECOVERY_SECONDS:-300}" chaos_cluster_recovered || chaos_fail "the release is not ready"
  prepare_org "$org" s0
  start_move "$org" s1 "$out"
  kill_subscriber
  if ! await_rest "$MOVE_ID" "${CHAOS_MOVE_TIMEOUT:-1800}" "$out/steps.tsv"; then
    chaos_log "the move did not rest"
    replication_state "$out/replication-state.tsv"
  fi
  wait "$MOVE_PID" || true
  move_json "$org" > "$out/final.json"
  chaos_log "the move rested: $(jq -c . "$out/final.json")"
  chaos_until "${CHAOS_RECOVERY_SECONDS:-300}" chaos_cluster_recovered || chaos_log "the release did not recover"
  verify_org_ledger "$org" "$out/ledger-verify.json"
  await_no_replication_objects "$out/replication.tsv"
  audit_report "$out" "$org"
  cp "$CHAOS_EVENTS" "$out/" 2> /dev/null || true
  report
}

main "$@"
