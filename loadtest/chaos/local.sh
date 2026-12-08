#!/usr/bin/env bash
# The chaos harness against processes on this machine (docs/ops/chaos.md, "Run it locally"):
# the same ledger, webhook, audit and budget checks as run.sh, with SIGKILL standing in for a
# pod deletion. Two `api,worker` nodes share a fresh database on CHAOS_ADMIN_DATABASE_URL's
# server and the S3 store at CHAOS_BLOB_ENDPOINT (tests/events/lib.sh serves them, with the
# `test_issuer` example in place of Pyloros). While the ledger uploads through both nodes, the
# harness kills node `chaos-a` and then the node holding `audit.writer` (found through
# `pg_locks` and the backends' `application_name`), restarting each. No RustFS kill and no
# partition: the shared compose stack is never touched. k6 is not used; the error budget counts
# the ledger's requests.
#
#   cargo build -p rustdrive --bin rustdrive --example test_issuer
#   CHAOS_ADMIN_DATABASE_URL=postgres://rustdrive:rustdrive@127.0.0.1:25432/rustdrive \
#   CHAOS_BLOB_ENDPOINT=http://127.0.0.1:29000 loadtest/chaos/local.sh
#
# The database (rustdrive_chaos_<pid>) is dropped at the end. Optional: EVENTS_BIN_DIR and
# EVENTS_SERVER_BIN (as in tests/events/lib.sh), CHAOS_OUT (.compat/chaos-local),
# CHAOS_LOAD_SECONDS (20 before and after the faults), CHAOS_SETTLE_SECONDS (10). Ports: api
# 18451/18452, metrics 18461/18462, receiver 18455, issuer 18456. Needs psql, jq, curl, python3.
set -euo pipefail

chaos_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo_root=$(cd "$chaos_dir/../.." && pwd)
: "${CHAOS_ADMIN_DATABASE_URL:?set CHAOS_ADMIN_DATABASE_URL}" "${CHAOS_BLOB_ENDPOINT:?set CHAOS_BLOB_ENDPOINT}"
database=rustdrive_chaos_$$
export EVENTS_DATABASE_URL=${CHAOS_ADMIN_DATABASE_URL%/*}/$database
export EVENTS_BLOB_ENDPOINT=$CHAOS_BLOB_ENDPOINT EVENTS_ISSUER_PORT=18456
CHAOS_OUT=${CHAOS_OUT:-$repo_root/.compat/chaos-local}
CHAOS_EVENTS=$CHAOS_OUT/timeline.jsonl
receiver=http://127.0.0.1:18455
# Bash 3.2 (macOS) has no associative arrays: per-node values by name.
pid_chaos_a='' pid_chaos_b=''
recovered_s=''

# shellcheck source=tests/events/lib.sh
. "$repo_root/tests/events/lib.sh"
# shellcheck source=loadtest/chaos/lib.sh
. "$chaos_dir/lib.sh"

local_cleanup() {
  local status=$?
  set +e
  for pid in "${events_pids[@]}"; do kill "$pid" 2> /dev/null && wait "$pid" 2> /dev/null; done
  psql "$CHAOS_ADMIN_DATABASE_URL" -Xq -c "DROP DATABASE IF EXISTS $database WITH (FORCE)" > /dev/null
  (exit "$status")
  events_cleanup
}
trap local_cleanup EXIT

# port NAME KIND: a node's api or metrics port.
port() {
  case $1/$2 in
    chaos-a/api) echo 18451 ;;
    chaos-b/api) echo 18452 ;;
    chaos-a/metrics) echo 18461 ;;
    chaos-b/metrics) echo 18462 ;;
  esac
}

node_pid() {
  case $1 in
    chaos-a) echo "$pid_chaos_a" ;;
    chaos-b) echo "$pid_chaos_b" ;;
  esac
}

serve() {
  events_serve "$1" api,worker "$(port "$1" api)" "$(port "$1" metrics)" \
    RUSTDRIVE_EGRESS__ALLOW_HTTP=true RUSTDRIVE_EGRESS__ALLOW_PRIVATE_TARGETS=true \
    RUSTDRIVE_WEBHOOKS__DISPATCH_INTERVAL_MS=200
  local pid=${events_pids[${#events_pids[@]} - 1]}
  case $1 in
    chaos-a) pid_chaos_a=$pid ;;
    chaos-b) pid_chaos_b=$pid ;;
  esac
}

# stop_node NAME: SIGKILL, as a forced pod deletion.
stop_node() {
  chaos_log "killing $1"
  kill -9 "$(node_pid "$1")"
  wait "$(node_pid "$1")" 2> /dev/null || true
}

# restart_node NAME: serves the node again; recovered_s is the seconds until it is ready.
restart_node() {
  local start
  start=$(date +%s)
  serve "$1"
  recovered_s=$(($(date +%s) - start))
}

# holder EXCLUDE SECONDS: the node holding audit.writer, other than EXCLUDE.
holder() {
  local deadline=$(($(date +%s) + $2)) name
  printf '%s\n' chaos-a chaos-b | grep -vx "$1" > "$events_work/nodes.tsv"
  while [ "$(date +%s)" -lt "$deadline" ]; do
    rm -rf "$events_work/metrics" && mkdir -p "$events_work/metrics"
    while read -r name; do
      curl -fsS -m 2 "http://127.0.0.1:$(port "$name" metrics)/metrics" > "$events_work/metrics/$name.prom" 2> /dev/null ||
        rm -f "$events_work/metrics/$name.prom"
    done < "$events_work/nodes.tsv"
    python3 -I "$chaos_dir/leader.py" sql --wait-seconds 5 | psql "$EVENTS_DATABASE_URL" -Xq > "$events_work/locks.txt" 2>&1 || true
    python3 -I "$chaos_dir/leader.py" pick --pods "$events_work/nodes.tsv" --locks "$events_work/locks.txt" \
      --metrics "$events_work/metrics" && return 0
  done
  return 1
}

fault_api() {
  stop_node chaos-a
  restart_node chaos-a
  chaos_event kill-api true node chaos-a recovered_s "$recovered_s"
}

fault_leader() {
  local leader start takeover ok=true
  leader=$(holder "" 60) || {
    chaos_event kill-leader false error "no node held audit.writer"
    return
  }
  chaos_log "audit.writer is held by $leader"
  stop_node "$leader"
  start=$(date +%s)
  if holder "$leader" "${CHAOS_TAKEOVER_SECONDS:-30}" > /dev/null; then
    takeover=$(($(date +%s) - start))
    [ "$takeover" -le "${CHAOS_TAKEOVER_SECONDS:-30}" ] || ok=false
  else
    takeover=none ok=false
  fi
  restart_node "$leader"
  chaos_event kill-leader "$ok" node "$leader" takeover_s "$takeover" recovered_s "$recovered_s"
}

tenant_results() {
  local tenant status
  psql "$EVENTS_DATABASE_URL" -XAtqc "SELECT org_id FROM tenants ORDER BY org_id" | while read -r tenant; do
    status=0
    "$events_server" admin audit verify --tenant "$tenant" >> "$CHAOS_OUT/audit.txt" 2>&1 || status=$?
    printf '%s\t%s\n' "$tenant" "$status"
  done
}

mkdir -p "$CHAOS_OUT"
rm -f "$CHAOS_OUT"/*
psql "$CHAOS_ADMIN_DATABASE_URL" -Xq -c "CREATE DATABASE $database" > /dev/null
events_setup
python3 -I "$repo_root/tests/events/receiver.py" 18455 2> "$events_work/receiver.log" &
events_pids+=($!)
events_wait 30 "the receiver" curl -fs -m 2 -o /dev/null "$receiver/deliveries"
serve chaos-a
serve chaos-b

apis=(--api "http://127.0.0.1:$(port chaos-a api)" --api "http://127.0.0.1:$(port chaos-b api)")
admin_token=$events_work/admin-token
folder=$(python3 -I "$chaos_dir/ledger.py" prepare "${apis[@]}" --token-file "$admin_token" --name chaos-local)
subscription=$(python3 -I "$chaos_dir/webhooks.py" setup "${apis[@]}" --token-file "$admin_token" \
  --folder "$folder" --target "$receiver/rustdrive" --receiver "$receiver")
python3 -I "$chaos_dir/ledger.py" upload "${apis[@]}" --token-file "$admin_token" --folder "$folder" \
  --ledger "$CHAOS_OUT/ledger.jsonl" --stats "$CHAOS_OUT/ledger-stats.json" \
  --stop-file "$events_work/ledger.stop" 2> "$CHAOS_OUT/ledger.log" &
ledger_pid=$!
events_pids+=("$ledger_pid")

sleep "${CHAOS_LOAD_SECONDS:-20}"
fault_api
chaos_settle
fault_leader
sleep "${CHAOS_LOAD_SECONDS:-20}"
touch "$events_work/ledger.stop"
wait "$ledger_pid"

verdict=$chaos_dir/verdict.py
python3 -I "$chaos_dir/ledger.py" verify "${apis[@]}" --token-file "$admin_token" \
  --ledger "$CHAOS_OUT/ledger.jsonl" --out "$CHAOS_OUT/ledger-verify.json" || true
python3 -I "$chaos_dir/webhooks.py" check "${apis[@]}" --token-file "$admin_token" --subscription "$subscription" \
  --receiver "$receiver" --ledger "$CHAOS_OUT/ledger.jsonl" --timeout 300 --out "$CHAOS_OUT/webhooks.json" || true
tenant_results > "$CHAOS_OUT/audit.tsv"
python3 -I "$verdict" audit --results "$CHAOS_OUT/audit.tsv" --out "$CHAOS_OUT/audit.json" || true
python3 -I "$verdict" timeline --events "$CHAOS_EVENTS" --out "$CHAOS_OUT/faults.json" || true
python3 -I "$verdict" budget --ledger-stats "$CHAOS_OUT/ledger-stats.json" --out "$CHAOS_OUT/budget.json" || true
python3 -I "$verdict" report --out "$CHAOS_OUT/chaos-report.json" ledger="$CHAOS_OUT/ledger-verify.json" \
  webhooks="$CHAOS_OUT/webhooks.json" audit="$CHAOS_OUT/audit.json" faults="$CHAOS_OUT/faults.json" \
  budget="$CHAOS_OUT/budget.json"
