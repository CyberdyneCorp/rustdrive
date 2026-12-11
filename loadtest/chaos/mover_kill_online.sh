#!/usr/bin/env bash
# Phase 9 chaos scenario (task 8.3, W2-SCALE; docs/ops/chaos.md#phase-9-online-moves): the node
# running an online move is killed in each online step, and another resumes it.
#
#   loadtest/chaos/mover_kill_online.sh
#
# After `run.sh up`: the organization `<RUSTDRIVE_KIND_ORG>-p9b` (CHAOS_MOVER_ORG) is placed on
# shard s0 with CHAOS_ORG_SEED_SECONDS (15) of uploads, then moves online to s1 from a worker
# pod. For each step of CHAOS_KILL_STEPS (every online step: preparing, syncing, catching_up,
# quiescing, fencing, draining, final_sync, verifying, cutting_over, post_verifying), in whatever
# order the move reaches them:
#
# 1. the stepper (online.sh start_stepper) holds the move's catalog row and lets the move's
#    records through one at a time, so even a step that lasts milliseconds is seen; once a node
#    waits on the row in that step, the stepper keeps the row: the node stalls at its next record
#    of the move and dies in the step, not after it;
# 2. the pod running the move (the worker running the CLI, the worker whose `tenants.mover`
#    singleton holds the lease: its lease owner starts with the pod name, or, while no node holds
#    the lease, the node waiting on the row) is force-deleted, and the scenario waits until its
#    connections to the catalog are gone;
# 3. the stepper goes on (the stalled statement terminated, as the dead node's would be), and
#    another node must take the move over: hold its lease, or move it past the step, within
#    CHAOS_RESUME_SECONDS (300; the lease is 60 s).
#
# A kill under the fence costs a fence attempt (the next node unfences once the budget is spent),
# so loadtest/chaos/values.yaml raises move.online.max_fence_attempts. Then:
#
# - the mover was killed in every step asked for, and each time another node resumed the move;
# - the move cut over and the catalog places the tenant on s1;
# - every upload of the organization's ledger downloads intact;
# - neither shard holds a replication object within CHAOS_JANITOR_SECONDS (660);
# - `rustdrive admin audit verify` passes for every organization.
#
# The report is CHAOS_OUT/mover_kill_online/mover-kill-report.json; kills.jsonl records each
# kill. The exit code says whether the scenario passed.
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
org=${CHAOS_MOVER_ORG:-$(chaos_org p9b)}
targets=${CHAOS_KILL_STEPS:-$ONLINE_STEPS}
out=$CHAOS_OUT/mover_kill_online
# What the stepper printed (online.sh start_stepper).
STEP_LOG=$out/stepper.log
kill_wait=${CHAOS_KILL_WAIT_SECONDS:-2400}

# holder_pod OWNER ADDRESS: the pod running the move: the CLI's worker, the pod a worker's ID
# names (`<pod>:<pid>:<start>`, the worker's HOSTNAME being its pod name), or, while no node
# holds the lease, the pod at ADDRESS (the node waiting on the move's row).
holder_pod() {
  case $1 in
    cli:*) echo "$MOVE_POD" ;;
    ?*) echo "${1%%:*}" ;;
    *) kc get pods -o json | jq -r --arg ip "$2" \
      'first(.items[] | select(.status.podIP == $ip) | .metadata.name) // empty' ;;
  esac
}

no_connections_from() {
  [ "$(connections_from "$1")" = 0 ]
}

# kill_holder N STEP OWNER ADDRESS: kills the pod running the move while the stepper stalls it at
# its Nth hit, lets the stepper go on and waits for another node to resume the move; appends the
# kill to kills.jsonl.
kill_holder() {
  local n=$1 step=$2 owner=$3 pod ip killed=false resumed=false resumed_by='' line start
  pod=$(holder_pod "$owner" "$4")
  ip=$(kc get pod "$pod" -o jsonpath='{.status.podIP}' 2> /dev/null || true)
  if [ -n "$ip" ] && chaos_delete "$pod"; then
    chaos_until 60 no_connections_from "$ip" && killed=true
  fi
  open_gate "$n"
  start=$(date +%s)
  chaos_log "killed $pod (${owner:-no lease owner}) in $step: $killed; waiting for another node"
  if line=$(await_resumed "$MOVE_ID" "$step" "${owner:--}" "${CHAOS_RESUME_SECONDS:-300}" | tail -n 1); then
    resumed=true
    resumed_by=$(cut -f3 <<< "$line")
    [ -n "$resumed_by" ] || resumed_by="(lease released; step $(cut -f4 <<< "$line"))"
  fi
  jq -nc --arg step "$step" --arg owner "$owner" --arg pod "$pod" --argjson killed "$killed" \
    --argjson resumed "$resumed" --arg by "$resumed_by" --argjson s "$(($(date +%s) - start))" \
    '{killed_in: $step, owner: $owner, pod: $pod, killed: $killed, resumed: $resumed,
      resumed_by: $by, resumed_s: $s}' >> "$out/kills.jsonl"
  chaos_event "kill-mover-$step" "$resumed" pod "$pod" owner "$owner" resumed_by "$resumed_by"
  chaos_until "${CHAOS_RECOVERY_SECONDS:-300}" chaos_cluster_recovered || chaos_log "the release did not recover"
}

# kill_in_each_step: kills the node running the move in each step of `targets` the stepper stops
# it in, until none is left, the move rests or CHAOS_KILL_WAIT_SECONDS (2400) ran out.
kill_in_each_step() {
  local kind n step owner waiting
  while next_hit $((kill_wait + 60)); do
    IFS='|' read -r kind n step owner waiting <<< "$STEP_LINE"
    [ "$kind" = HIT ] || break
    kill_holder "$n" "$step" "$owner" "${waiting%%,*}"
  done
  chaos_log "the stepper ended: ${STEP_LINE:-no answer in time}"
  stop_stepper
}

report() {
  local verdict=$chaos_dir/verdict.py
  python3 -I "$verdict" mover-kill --kills "$out/kills.jsonl" --steps "$targets" --final "$out/final.json" \
    --out "$out/mover-kill.json" || true
  python3 -I "$verdict" replication --objects "$out/replication.tsv" --out "$out/replication.json" || true
  python3 -I "$verdict" report --out "$out/mover-kill-report.json" mover_kill="$out/mover-kill.json" \
    ledger="$out/ledger-verify.json" replication="$out/replication.json" audit="$out/audit.json"
}

main() {
  mkdir -p "$out"
  rm -f "$CHAOS_EVENTS" "$out/kills.jsonl" "$out/steps.tsv"
  touch "$out/kills.jsonl"
  chaos_until "${CHAOS_RECOVERY_SECONDS:-300}" chaos_cluster_recovered || chaos_fail "the release is not ready"
  prepare_org "$org" s0
  # The stepper starts first, so it sees the move's first step; the move and the watcher must not
  # hold its sessions' file descriptors (online.sh stop_stepper).
  start_stepper "$org" "$targets" "$kill_wait"
  start_move "$org" s1 "$out" 7>&- 8>&-
  await_rest "$MOVE_ID" "${CHAOS_MOVE_TIMEOUT:-3600}" "$out/steps.tsv" 7>&- 8>&- &
  local watcher=$!
  kill_in_each_step
  if ! wait "$watcher"; then
    chaos_log "the move did not rest"
    replication_state "$out/replication-state.tsv"
  fi
  wait "$MOVE_PID" || true
  move_json "$org" > "$out/final.json"
  chaos_log "the move rested: $(jq -c . "$out/final.json")"
  verify_org_ledger "$org" "$out/ledger-verify.json"
  await_no_replication_objects "$out/replication.tsv"
  audit_report "$out"
  cp "$CHAOS_EVENTS" "$out/" 2> /dev/null || true
  report
}

main "$@"
