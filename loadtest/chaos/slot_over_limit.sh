#!/usr/bin/env bash
# Phase 9 chaos scenario (task 8.3, W2-SCALE; docs/ops/chaos.md#phase-9-online-moves): an online
# move's slot outgrows its share of max_slot_wal_keep_size while the subscriber is stalled.
#
#   loadtest/chaos/slot_over_limit.sh
#
# After `run.sh up`: shard s1's server (the source here, whose slots retain WAL) restarts with a
# small max_slot_wal_keep_size, CHAOS_SLOT_KEEP (256MB; a server argument in its StatefulSet,
# which ALTER SYSTEM cannot override). The organization `<RUSTDRIVE_KIND_ORG>-p9c`
# (CHAOS_SLOT_ORG) is placed on s1 with CHAOS_ORG_SEED_SECONDS (15) of uploads and moves online
# to s0 (`--force`: planned's WAL estimate would refuse nothing here, but the limit is small on
# purpose). Once the move syncs (within CHAOS_SYNC_WAIT_SECONDS, 900), the subscription's
# workers on s0 are stopped (SIGSTOP), and s1 writes CHAOS_WAL_ROWS (100000) rows per round into a scratch table of its `postgres` database,
# a few MB of WAL each, sampling the move's slots (retained WAL, wal_status) and pg_wal's size
# every round. As soon as the move aborts, or a slot is past its limit, the workers continue
# (SIGCONT) so the abort can tear the subscription down. Then:
#
# - the move aborted because its slots retained move.online.max_retained_wal_fraction of the
#   limit, before any slot was `unreserved` or `lost`; the slots never retained the whole limit,
#   which bounds the disk the move costs the source (s1's pg_wal within max_slot_wal_keep_size +
#   max_wal_size is a sanity check only: max_wal_size dominates it on kind);
# - the tenant is still on s1, every upload of its ledger downloads intact;
# - neither shard holds a replication object within CHAOS_JANITOR_SECONDS (660);
# - `rustdrive admin audit verify` passes for every organization.
#
# Afterwards the scratch table is dropped and s1 restarts with its own max_slot_wal_keep_size,
# also when the scenario fails. The report is CHAOS_OUT/slot_over_limit/slot-over-limit-report.json;
# the exit code says whether the scenario passed.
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
org=${CHAOS_SLOT_ORG:-$(chaos_org p9c)}
s1_sts=${CHAOS_S1_STATEFULSET:-postgres-s1}
out=$CHAOS_OUT/slot_over_limit
# The subscription workers stopped on s0, and s1's own max_slot_wal_keep_size, for the cleanup.
stopped=
original_keep=

# keep_arg: s1's max_slot_wal_keep_size server argument.
keep_arg() {
  kc get statefulset "$s1_sts" -o json | jq -r '.spec.template.spec.containers[]
    | select(.name == "postgres") | .args[] | select(startswith("max_slot_wal_keep_size="))
    | ltrimstr("max_slot_wal_keep_size=")'
}

keep_is() {
  [ "$(psql_in "$CHAOS_S1_POD" rustdrive <<< 'SHOW max_slot_wal_keep_size' 2> /dev/null)" = "$1" ]
}

replaced() {
  [ "$(chaos_uid "$CHAOS_S1_POD" 2> /dev/null)" != "$1" ] &&
    [ -n "$(chaos_live_pods "app.kubernetes.io/name=$s1_sts")" ]
}

# set_keep SIZE: s1's server restarted with max_slot_wal_keep_size=SIZE (a rolling update of its
# StatefulSet replaces the pod on the same volume).
set_keep() {
  local uid
  uid=$(chaos_uid "$CHAOS_S1_POD")
  chaos_log "restarting $s1_sts with max_slot_wal_keep_size=$1"
  kc get statefulset "$s1_sts" -o json | jq --arg arg "max_slot_wal_keep_size=$1" '
    (.spec.template.spec.containers[] | select(.name == "postgres") | .args)
      |= map(if startswith("max_slot_wal_keep_size=") then $arg else . end)' | kc replace -f - > /dev/null
  chaos_until "${CHAOS_RECOVERY_SECONDS:-300}" replaced "$uid" || chaos_fail "$s1_sts was not replaced"
  chaos_until 60 keep_is "$1" || chaos_fail "$s1_sts does not run with max_slot_wal_keep_size=$1"
}

# subscription_workers: the PIDs of the move's subscription workers on s0.
subscription_workers() {
  local name
  name=$(catalog_sql <<< "SELECT replication->>'name' FROM tenant_moves WHERE id = '$MOVE_ID'")
  [ -n "$name" ] || return 0
  psql_in "$CHAOS_S0_POD" rustdrive -v name="$name" <<< \
    "SELECT pid FROM pg_stat_subscription WHERE subname = :'name' AND pid IS NOT NULL"
}

# signal_workers SIGNAL PID...: SIGSTOP or SIGCONT to subscription workers in s0's server.
signal_workers() {
  local signal=$1
  shift
  [ "$#" -gt 0 ] || return 0
  kc exec "$CHAOS_S0_POD" -c postgres -- kill "-$signal" "$@" 2> /dev/null || true
}

# stall: stops every worker of the subscription, also one that started since the last round.
stall() {
  local pids
  pids=$(subscription_workers | tr '\n' ' ')
  # shellcheck disable=SC2086 # one argument per PID
  signal_workers STOP $pids
  stopped=$(tr ' ' '\n' <<< "$stopped $pids" | grep . | sort -u | tr '\n' ' ' || true)
}

resume_workers() {
  # shellcheck disable=SC2086 # one argument per PID
  signal_workers CONT $stopped
  stopped=
}

cleanup() {
  local status=$?
  resume_workers
  psql_in "$CHAOS_S1_POD" postgres <<< 'DROP TABLE IF EXISTS chaos_wal' > /dev/null 2>&1 || true
  if [ -n "$original_keep" ] && ! keep_is "$original_keep"; then
    (set_keep "$original_keep") || chaos_log "could not restore max_slot_wal_keep_size=$original_keep"
  fi
  rm -rf "$CHAOS_WORK"
  exit "$status"
}
trap cleanup EXIT

SAMPLE_SQL="SELECT coalesce(max(pg_current_wal_lsn() - restart_lsn), 0)::bigint,
  coalesce(string_agg(DISTINCT wal_status, ','), ''), (SELECT sum(size) FROM pg_ls_waldir())::bigint
FROM pg_replication_slots WHERE slot_name LIKE 'rd\\_move\\_%' OR slot_name LIKE 'pg\\_%\\_sync\\_%'"

# write_wal_round: CHAOS_WAL_ROWS rows into s1's scratch table, then one sample line of the
# move's slots and state into samples.jsonl; status 1 once the round should be the last.
write_wal_round() {
  local sample move
  psql_in "$CHAOS_S1_POD" postgres > /dev/null << SQL
CREATE TABLE IF NOT EXISTS chaos_wal (n int, t text);
INSERT INTO chaos_wal SELECT g, md5(g::text) FROM generate_series(1, ${CHAOS_WAL_ROWS:-100000}) g;
SQL
  sample=$(psql_in "$CHAOS_S1_POD" rustdrive <<< "$SAMPLE_SQL")
  move=$(org_move "$org")
  jq -nc --arg sample "$sample" --arg move "$move" '($sample | split("\t")) as $s
    | ($move | split("\t")) as $m | {at: now, retained: ($s[0] | tonumber),
      statuses: ($s[1] | split(",")), pg_wal: (($s[2] // "0") | tonumber), step: $m[1],
      abort_requested: ($m[6] == "t"), error: $m[7]}' | tee -a "$out/samples.jsonl" |
    jq -e '.step != "aborted" and (.abort_requested | not) and .error == ""
      and (any(.statuses[]; . == "unreserved" or . == "lost") | not)' > /dev/null
}

# overgrow: stalls the subscriber and writes WAL on s1 until the move gives up (or a slot is
# past its limit, or CHAOS_SLOT_SECONDS, 600, are up), then lets the subscriber go.
overgrow() {
  local deadline=$(($(date +%s) + ${CHAOS_SLOT_SECONDS:-600}))
  chaos_log "stalling the subscriber and writing WAL on s1"
  stall
  while [ "$(date +%s)" -lt "$deadline" ] && write_wal_round; do
    stall
  done
  resume_workers
  chaos_event slot-over-limit true rounds "$(grep -c . "$out/samples.jsonl" || true)"
}

limits_json() {
  psql_in "$CHAOS_S1_POD" rustdrive <<< "SELECT pg_size_bytes(current_setting('max_slot_wal_keep_size')),
    pg_size_bytes(current_setting('max_wal_size'))" |
    jq -R 'split("\t") | {keep_bytes: (.[0] | tonumber), max_wal_bytes: (.[1] | tonumber)}'
}

report() {
  local verdict=$chaos_dir/verdict.py
  python3 -I "$verdict" slot-over-limit --samples "$out/samples.jsonl" --final "$out/final.json" \
    --limits "$out/limits.json" --out "$out/slot.json" || true
  python3 -I "$verdict" replication --objects "$out/replication.tsv" --out "$out/replication.json" || true
  python3 -I "$verdict" report --out "$out/slot-over-limit-report.json" slot_over_limit="$out/slot.json" \
    ledger="$out/ledger-verify.json" replication="$out/replication.json" audit="$out/audit.json"
}

main() {
  local step
  mkdir -p "$out"
  rm -f "$CHAOS_EVENTS" "$out/samples.jsonl" "$out/steps.tsv"
  chaos_until "${CHAOS_RECOVERY_SECONDS:-300}" chaos_cluster_recovered || chaos_fail "the release is not ready"
  prepare_org "$org" s1
  original_keep=$(keep_arg)
  [ -n "$original_keep" ] || chaos_fail "$s1_sts has no max_slot_wal_keep_size argument"
  set_keep "${CHAOS_SLOT_KEEP:-256MB}"
  chaos_until "${CHAOS_RECOVERY_SECONDS:-300}" chaos_cluster_recovered || chaos_fail "the release did not recover"
  limits_json > "$out/limits.json"
  start_move "$org" s0 "$out" --force
  await_sync "$MOVE_ID" "$out/steps.tsv" || true
  step=$(tail -n 1 "$out/steps.tsv" | cut -f2)
  if [[ $step =~ ^(syncing|catching_up)$ ]]; then
    overgrow
  else
    chaos_log "the move was never seen syncing (last step: $step)"
  fi
  await_rest "$MOVE_ID" "${CHAOS_MOVE_TIMEOUT:-1800}" "$out/steps.tsv" || chaos_log "the move did not rest"
  wait "$MOVE_PID" || true
  move_json "$org" > "$out/final.json"
  chaos_log "the move rested: $(jq -c . "$out/final.json")"
  verify_org_ledger "$org" "$out/ledger-verify.json"
  await_no_replication_objects "$out/replication.tsv"
  audit_report "$out" "$org"
  cp "$CHAOS_EVENTS" "$out/" 2> /dev/null || true
  report
}

main "$@"
