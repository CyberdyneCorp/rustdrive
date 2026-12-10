# shellcheck shell=bash
# shellcheck disable=SC2154 # api and chaos_dir come from client.sh, sourced first
# What the phase-9 chaos scenarios share (task 8.3, W2-SCALE; docs/ops/chaos.md#phase-9-online-moves):
# SQL on the kind shard servers and the catalog, the organizations the scenarios move, an online
# move started in a worker pod, the move's step timeline, a hold on the move's catalog row, and
# the replication objects left on both shards. Sourced after lib.sh, kube.sh and client.sh.
#
# The shard servers are kind's StatefulSet pods (deploy/kind/postgres*.yaml): CHAOS_S0_POD
# (postgres-0: shard s0 and the catalog database CHAOS_CATALOG_DB, rustdrive_catalog) and
# CHAOS_S1_POD (postgres-s1-0). psql runs in their `postgres` container as the server's
# superuser over the local socket.
#
# The scenarios move organizations of their own, `<RUSTDRIVE_KIND_ORG>-p9a`, `-p9b` and `-p9c`
# (CHAOS_ORG_BASE overrides the prefix), for which the test issuer mints tokens
# (deploy/kind/test-issuer.yaml): a tenant cannot move back onto a shard it left within the
# source retention, so each scenario needs a tenant that has not moved yet.

CHAOS_S0_POD=${CHAOS_S0_POD:-postgres-0}
CHAOS_S1_POD=${CHAOS_S1_POD:-postgres-s1-0}
CHAOS_CATALOG_DB=${CHAOS_CATALOG_DB:-rustdrive_catalog}
# The catalog's tables live in this schema of its database (migrations-catalog/1150_catalog.sql);
# every psql here runs with it on its search_path (PGOPTIONS), before the default schema.
CHAOS_CATALOG_SCHEMA=${CHAOS_CATALOG_SCHEMA:-rustdrive_catalog}
PG_OPTIONS="-c search_path=$CHAOS_CATALOG_SCHEMA,public"
# The online steps a mover can die in (design.md, "Testing"), in order.
# shellcheck disable=SC2034 # read by the scripts sourcing this file
ONLINE_STEPS="preparing syncing catching_up quiescing fencing draining final_sync verifying cutting_over post_verifying"
# Where a move rests: it cut over, finished or aborted.
RESTED='cleanup_pending|done|aborted'

# shard_pod SHARD: the server pod of shard s0 or s1.
shard_pod() {
  case $1 in
    s0) echo "$CHAOS_S0_POD" ;;
    s1) echo "$CHAOS_S1_POD" ;;
    *) chaos_fail "no server pod for shard $1" ;;
  esac
}

# other_shard SHARD: s1 for s0, s0 for s1.
other_shard() {
  case $1 in
    s0) echo s1 ;;
    s1) echo s0 ;;
    *) chaos_fail "no other shard for $1" ;;
  esac
}

# psql_in POD DB [PSQL ARGS...]: psql in POD's server on DB, SQL on stdin; tuples only,
# unaligned, tab-separated, stopping at the first error.
psql_in() {
  local pod=$1 db=$2
  shift 2
  kc exec -i "$pod" -c postgres -- env PGOPTIONS="$PG_OPTIONS" psql -XqtA -F $'\t' -v ON_ERROR_STOP=1 -U rustdrive -d "$db" "$@"
}

catalog_sql() {
  psql_in "$CHAOS_S0_POD" "$CHAOS_CATALOG_DB" "$@"
}

# valid_uuid VALUE: fails unless VALUE is a UUID (it is spliced into SQL run inside a pod).
valid_uuid() {
  [[ $1 =~ ^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$ ]] || chaos_fail "not a move ID: '$1'"
}

# org_move ORG: ORG's last move as one tab-separated line, `id step lease_owner from to
# fence_attempts abort_requested error` (owner and error empty when unset), or nothing.
org_move() {
  catalog_sql -v org="$1" << 'SQL'
SELECT m.id, m.step, coalesce(m.lease_owner, ''), m.from_shard, m.to_shard, m.fence_attempts,
       m.abort_requested_at IS NOT NULL,
       coalesce(regexp_replace(m.error, '\s+', ' ', 'g'), '')
FROM tenant_moves m JOIN tenant_placements p USING (tenant_id)
WHERE p.org_id = :'org'
ORDER BY m.started_at DESC LIMIT 1
SQL
}

# move_field LINE N: field N (1-based) of an org_move line.
move_field() {
  cut -f "$2" <<< "$1"
}

# org_shard ORG: the shard the catalog places ORG on (nothing when unplaced).
org_shard() {
  catalog_sql -v org="$1" <<< "SELECT shard_id FROM tenant_placements WHERE org_id = :'org'"
}

# move_json ORG: ORG's last move and placement as JSON (`final.json` of a scenario).
move_json() {
  local line
  line=$(org_move "$1")
  jq -n --arg line "$line" --arg shard "$(org_shard "$1")" '($line | split("\t")) as $f | {
    id: $f[0], step: $f[1], lease_owner: $f[2], from: $f[3], to: $f[4],
    fence_attempts: (($f[5] // "0") | tonumber), abort_requested: ($f[6] == "t"),
    error: $f[7], shard: $shard}'
}

# chaos_org SUFFIX: one of the organizations the test issuer mints tokens for (p9a, p9b, p9c).
chaos_org() {
  echo "${CHAOS_ORG_BASE:-${RUSTDRIVE_KIND_ORG:?set RUSTDRIVE_KIND_ORG}}-$1"
}

# prepare_org ORG SHARD: ORG placed on SHARD and active there, its admin token in the client pod
# (/work/ORG.admin.token) and CHAOS_ORG_SEED_SECONDS (15) of uploads in a folder of its own, the
# ledger /work/out/ORG-ledger.jsonl, so its move has rows to copy and uploads to check.
prepare_org() {
  local org=$1 shard=$2 placed pod folder token=/work/$1.admin.token
  kc exec deploy/test-issuer -c tokens -- cat "/tokens/admin-token.$org" |
    in_client sh -c "umask 077 && cat > $token"
  placed=$(org_shard "$org")
  if [ -z "$placed" ]; then
    pod=$(chaos_live_pods "$(chaos_role api)" | head -n 1 | cut -f1)
    kc exec "$pod" -c rustdrive -- rustdrive admin tenant place --org "$org" --shard "$shard" >&2
  elif [ "$placed" != "$shard" ]; then
    chaos_fail "$org is on $placed, not $shard: it moved in an earlier run; start a fresh cluster"
  fi
  # The first request activates the placement and creates the tenant on its shard.
  folder=$(in_client python3 -I /work/repo/loadtest/chaos/ledger.py prepare --api "$api" \
    --token-file "$token" --name "p9-$(date -u +%Y%m%dT%H%M%S)")
  chaos_log "$org on $shard: uploading into folder $folder"
  in_client rm -f "/work/out/$org.stop"
  # shellcheck disable=SC2016 # expanded by the pod's shell
  in_client sh -c 'python3 -I /work/repo/loadtest/chaos/ledger.py upload --api "$1" --token-file "$2" \
      --folder "$3" --ledger "/work/out/$4-ledger.jsonl" --stats "/work/out/$4-stats.json" \
      --stop-file "/work/out/$4.stop" > "/work/out/$4-upload.log" 2>&1 &
    sleep "$5"; touch "/work/out/$4.stop"; wait' sh "$api" "$token" "$folder" "$org" \
    "${CHAOS_ORG_SEED_SECONDS:-15}"
}

# verify_org_ledger ORG OUT: every upload of ORG's ledger downloads intact (ledger.py verify).
verify_org_ledger() {
  in_client python3 -I /work/repo/loadtest/chaos/ledger.py verify --api "$api" \
    --token-file "/work/$1.admin.token" --ledger "/work/out/$1-ledger.jsonl" \
    --out "/work/out/$1-ledger-verify.json" > /dev/null || true
  in_client cat "/work/out/$1-ledger-verify.json" > "$2" 2> /dev/null || echo '{"ok": false, "error": "no ledger verdict"}' > "$2"
}

# start_move ORG TO OUTDIR [ARGS...]: `rustdrive admin tenant move --org ORG --to TO --mode online
# ARGS` in a worker pod, in the background; its output goes to OUTDIR/move.txt and its exit code
# to OUTDIR/move-exit-code. Sets MOVE_POD (the worker running it), MOVE_PID (the local kubectl)
# and MOVE_ID once the catalog records a move other than ORG's previous one.
start_move() {
  local org=$1 to=$2 dir=$3 before
  shift 3
  before=$(move_field "$(org_move "$org")" 1)
  MOVE_POD=$(chaos_live_pods "$(chaos_role worker)" | head -n 1 | cut -f1)
  [ -n "$MOVE_POD" ] || chaos_fail "no ready worker pod"
  chaos_log "moving $org to $to online in $MOVE_POD"
  rm -f "$dir/move-exit-code"
  (
    status=0
    kc exec "$MOVE_POD" -c rustdrive -- rustdrive admin tenant move --org "$org" --to "$to" \
      --mode online "$@" > "$dir/move.txt" 2>&1 || status=$?
    echo "$status" > "$dir/move-exit-code"
  ) &
  # shellcheck disable=SC2034 # waited for by the scenario scripts
  MOVE_PID=$!
  MOVE_ID=
  chaos_until 120 new_move "$org" "$before" || chaos_fail "no move of $org was recorded (see $dir/move.txt)"
  valid_uuid "$MOVE_ID"
}

# new_move ORG BEFORE: sets MOVE_ID to ORG's last move; fails while that is still BEFORE.
new_move() {
  MOVE_ID=$(move_field "$(org_move "$1")" 1)
  [ -n "$MOVE_ID" ] && [ "$MOVE_ID" != "$2" ]
}

# WATCH_SCRIPT: the poll loop watch_query runs in the catalog's server pod. Arguments: the query
# (one row: unix ms, then the state's fields), the database, the seconds to watch, and an extended
# regex; prints the row at each state change and exits 0 once the state's first field matches the
# regex, 1 when the time is up.
# shellcheck disable=SC2016 # expanded by the pod's shell
WATCH_SCRIPT='tab=$(printf "\t"); last=; end=$(($(date +%s) + $3))
while [ "$(date +%s)" -lt "$end" ]; do
  row=$(psql -XqtA -F "$tab" -U rustdrive -d "$2" -c "$1" 2> /dev/null) || row=
  state=${row#*"$tab"}
  if [ -n "$row" ] && [ "$state" != "$last" ]; then echo "$row"; last=$state; fi
  if [ -n "$row" ] && echo "${state%%"$tab"*}" | grep -Eqx "$4"; then exit 0; fi
  sleep 0.05
done
exit 1'

# watch_query QUERY SECONDS REGEX: polls the catalog with QUERY every 50 ms (WATCH_SCRIPT).
watch_query() {
  kc exec "$CHAOS_S0_POD" -c postgres -- env PGOPTIONS="$PG_OPTIONS" sh -c "$WATCH_SCRIPT" sh "$1" "$CHAOS_CATALOG_DB" "$2" "$3"
}

# watch_move ID SECONDS REGEX: polls move ID's catalog row every 50 ms for up to SECONDS and
# prints its timeline, one `unix_ms<TAB>step<TAB>lease_owner<TAB>fence_attempts` line per change,
# until its step matches the extended regex REGEX (status 0) or the time is up (1).
watch_move() {
  valid_uuid "$1"
  watch_query "SELECT (extract(epoch FROM clock_timestamp()) * 1000)::bigint, step,
    coalesce(lease_owner, ''), fence_attempts FROM tenant_moves WHERE id = '$1'" "$2" "$3"
}

# await_resumed ID STEP OWNER SECONDS: waits until a node other than OWNER holds move ID's lease,
# or the move left STEP (it can only move on under a lease); prints the timeline, its last line
# `unix_ms<TAB>resumed<TAB>lease_owner<TAB>step`.
await_resumed() {
  valid_uuid "$1"
  [[ $2 =~ ^[a-z_]+$ && $3 =~ ^[A-Za-z0-9._:-]+$ ]] || chaos_fail "unexpected step or owner: '$2' '$3'"
  watch_query "SELECT (extract(epoch FROM clock_timestamp()) * 1000)::bigint,
    CASE WHEN (lease_owner IS NOT NULL AND lease_owner <> '$3') OR step <> '$2'
      THEN 'resumed' ELSE 'waiting' END, coalesce(lease_owner, ''), step
    FROM tenant_moves WHERE id = '$1'" "$4" resumed
}

# await_rest ID SECONDS OUT: the move's timeline into OUT (appended) until it rests.
await_rest() {
  watch_move "$1" "$2" "$RESTED" >> "$3"
}

# hold_move ID STEPS SECONDS: waits up to SECONDS for move ID to be in one of STEPS (a
# space-separated list) with a node holding its lease, then holds its catalog row (`FOR UPDATE`
# in an open transaction), so that node stalls at its next record of the move. Sets HOLD_LINE to
# `step<TAB>lease_owner` once it holds, to the move's step when it rested first or the time ran
# out. The hold lasts until release_hold: the psql session runs in the background on file
# descriptor 7 of the calling shell, so never call this in a command substitution.
hold_move() {
  local id=$1 steps fifo=$CHAOS_WORK/hold.fifo out=$CHAOS_WORK/hold.out
  valid_uuid "$id"
  # shellcheck disable=SC2086 # one quoted SQL literal per step
  steps=$(printf "'%s'," $2)
  rm -f "$fifo" "$out" && mkfifo "$fifo"
  kc exec -i "$CHAOS_S0_POD" -c postgres -- env PGOPTIONS="$PG_OPTIONS" psql -XqtA -F $'\t' -U rustdrive \
    -d "$CHAOS_CATALOG_DB" < "$fifo" > "$out" 2>&1 &
  HOLD_PID=$!
  exec 7> "$fifo"
  cat >&7 << SQL
BEGIN;
DO \$\$
BEGIN
  FOR i IN 1..($3 * 50) LOOP
    PERFORM 1 FROM tenant_moves WHERE id = '$id' AND step IN (${steps%,})
      AND lease_owner IS NOT NULL AND lease_until > clock_timestamp()
      FOR UPDATE SKIP LOCKED;
    EXIT WHEN FOUND;
    PERFORM 1 FROM tenant_moves WHERE id = '$id' AND step IN ('cleanup_pending', 'done', 'aborted');
    EXIT WHEN FOUND;
    PERFORM pg_sleep(0.02);
  END LOOP;
END
\$\$;
SELECT step, coalesce(lease_owner, '') FROM tenant_moves WHERE id = '$id';
SQL
  chaos_until $(($3 + 30)) test -s "$out" || true
  # shellcheck disable=SC2034 # read by mover_kill_online.sh
  HOLD_LINE=$(head -n 1 "$out")
}

# release_hold: ends the hold. The stalled node's statement, still waiting on the row (a backend
# blocked on a lock does not notice its client is gone), is terminated first, as the dead
# node's connection would be, so it cannot commit after the hold.
release_hold() {
  cat >&7 << 'SQL'
SELECT pg_stat_clear_snapshot();
SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity
WHERE pg_backend_pid() = ANY (pg_blocking_pids(pid));
ROLLBACK;
SQL
  exec 7>&-
  wait "$HOLD_PID" 2> /dev/null || true
  cat "$CHAOS_WORK/hold.out" >> "${HOLD_LOG:-/dev/null}"
}

# connections_from IP: the catalog server's connections from IP that are not waiting on a lock.
connections_from() {
  catalog_sql -v ip="$1" <<< "SELECT count(*) FROM pg_stat_activity
    WHERE client_addr = :'ip'::inet AND wait_event_type IS DISTINCT FROM 'Lock'"
}

# REPLICATION_SQL: the replication objects of online moves in one shard server, one
# `kind<TAB>count` row per kind: publications, subscriptions and slots named after a move,
# table-sync slots, the subscriptions' replication origins, and `move_replication` records.
REPLICATION_SQL="SELECT 'publication', count(*) FROM pg_publication WHERE pubname LIKE 'rd\\_move\\_%'
UNION ALL SELECT 'subscription', count(*) FROM pg_subscription WHERE subname LIKE 'rd\\_move\\_%'
UNION ALL SELECT 'slot', count(*) FROM pg_replication_slots
  WHERE slot_name LIKE 'rd\\_move\\_%' OR slot_name LIKE 'pg\\_%\\_sync\\_%'
UNION ALL SELECT 'origin', count(*) FROM pg_replication_origin WHERE roname LIKE 'pg\\_%'
UNION ALL SELECT 'record', count(*) FROM move_replication"

# replication_objects: `shard<TAB>kind<TAB>count` for both shards; a shard that does not answer
# gives a `shard<TAB>unreachable<TAB>1` line.
replication_objects() {
  local shard rows row
  for shard in s0 s1; do
    if rows=$(psql_in "$(shard_pod "$shard")" rustdrive <<< "$REPLICATION_SQL" 2> /dev/null); then
      while IFS= read -r row; do printf '%s\t%s\n' "$shard" "$row"; done <<< "$rows"
    else
      printf '%s\tunreachable\t1\n' "$shard"
    fi
  done
}

# no_replication_objects OUT: whether both shards hold no replication object (written to OUT).
no_replication_objects() {
  replication_objects > "$1"
  ! awk -F'\t' '$3 != 0 { found = 1 } END { exit !found }' "$1"
}

# await_no_replication_objects OUT: polls until both shards hold no replication object, for up to
# CHAOS_JANITOR_SECONDS (660: the replication janitor's 10-minute period and a minute, so an object
# a teardown left is the janitor's to drop); OUT gets the last sample and verdict.py's verdict
# reads it.
await_no_replication_objects() {
  local started
  started=$(date +%s)
  chaos_until "${CHAOS_JANITOR_SECONDS:-660}" no_replication_objects "$1" || true
  chaos_log "replication objects after $(($(date +%s) - started)) s: $(awk -F'\t' '$3 != 0' "$1" | tr '\n' ' ')"
}

# audit_report OUT: audit verify for every organization (client.sh) into OUT/audit.tsv, judged.
audit_report() {
  : > "$CHAOS_OUT/audit.txt"
  audit_results > "$1/audit.tsv" || chaos_log "listing or verifying the tenants failed"
  cp "$CHAOS_OUT/audit.txt" "$1/" 2> /dev/null || true
  python3 -I "$chaos_dir/verdict.py" audit --results "$1/audit.tsv" --out "$1/audit.json" || true
}
