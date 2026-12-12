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

# restart_count POD: how often the kubelet restarted POD's `postgres` container.
restart_count() {
  kc get pod "$1" -o jsonpath='{.status.containerStatuses[?(@.name=="postgres")].restartCount}'
}

pod_ready() {
  [ "$(kc get pod "$1" -o jsonpath='{.status.conditions[?(@.type=="Ready")].status}')" = True ]
}

# server_restarted POD BEFORE: POD's container restarted since it counted BEFORE restarts, and
# the pod is ready again.
server_restarted() {
  local count
  count=$(restart_count "$1" 2> /dev/null) || return 1
  [[ $count =~ ^[0-9]+$ ]] && [ "$count" -gt "$2" ] && pod_ready "$1" 2> /dev/null
}

# crash_server POD: an immediate shutdown of POD's PostgreSQL, as on a crash: SIGQUIT to the
# postmaster (PID 1 of the `postgres` container; the kernel drops a SIGKILL to a namespace's init
# from inside it), which exits without a checkpoint, so the next start runs crash recovery. The
# kubelet restarts the container in the same pod. Deleting the StatefulSet's pod instead could
# start its replacement on the same volume while the old container still stops: two servers on
# one data directory. Waits up to CHAOS_RECOVERY_SECONDS (300) for the restarted server to be
# ready; status 1 when it is not.
crash_server() {
  local before
  before=$(restart_count "$1")
  [[ $before =~ ^[0-9]+$ ]] || chaos_fail "no restart count for the postgres container of $1"
  chaos_log "crashing the server in $1 (SIGQUIT to its postmaster)"
  # The exec can end in error as the container stops under it; the restart count tells.
  kc exec "$1" -c postgres -- kill -QUIT 1 || chaos_log "the exec of the kill in $1 ended in error"
  chaos_until "${CHAOS_RECOVERY_SECONDS:-300}" server_restarted "$1" "$before"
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

# await_sync ID OUT: the move's timeline into OUT (appended) until it syncs (`syncing` or
# `catching_up`) or rests, for up to CHAOS_SYNC_WAIT_SECONDS (900); status 1 when the time ran out.
await_sync() {
  watch_move "$1" "${CHAOS_SYNC_WAIT_SECONDS:-900}" "syncing|catching_up|$RESTED" >> "$2"
}

# await_rest ID SECONDS OUT: the move's timeline into OUT (appended) until it rests.
await_rest() {
  watch_move "$1" "$2" "$RESTED" >> "$3"
}

# The stepper (mover_kill_online.sh): a psql session that holds move ID's catalog row (`FOR
# UPDATE`) while a node holds the move's lease and lets that node's records through one at a time:
# it commits whenever a node waits on the row and locks the row again before that node's next
# record (the waiting node holds the row's tuple lock, so it goes first), so no step passes
# unseen, however short. Claims skip a locked row (`FOR UPDATE SKIP LOCKED`), so the stepper
# leaves the row free while no lease is live, for a node to take the move over (the lease holder
# itself only renews and records, which wait on the row).
# When a node waits on the row while the row is in a step still to kill, that node is stalled at
# its next record in the step: the stepper prints `HIT|n|step|lease_owner|addresses of the waiting
# nodes` and keeps the row until gate n opens; then it terminates the statements still waiting on
# the row (the killed node's, as its dead connection would be) and goes on. It prints `END|step`
# when the move rests, no step is left or the time ran out. The gates are advisory locks that a
# second session holds from the start. Both sessions run in the background on file descriptors 7
# and 8 of the calling shell, so never call these in a command substitution.
STEP_GATE_KEY=917400000

catalog_session() {
  kc exec -i "$CHAOS_S0_POD" -c postgres -- env PGOPTIONS="$PG_OPTIONS" psql -XqtA -U rustdrive \
    -d "$CHAOS_CATALOG_DB"
}

# stepper_sql ORG STEPS SECONDS: the stepper's statement (STEPS: quoted SQL literals, comma-separated).
stepper_sql() {
  cat << SQL
SET lock_timeout = 0;
DO \$\$
DECLARE
  remaining text[] := ARRAY[$2]::text[];
  deadline timestamptz := clock_timestamp() + interval '$3 seconds';
  n int := 0;
  s text;
  owner text;
  until timestamptz;
  live boolean;
  waiting text;
  mid uuid;
BEGIN
  LOOP
    SELECT m.id INTO mid FROM tenant_moves m JOIN tenant_placements p USING (tenant_id)
      WHERE p.org_id = '$1' AND m.finished_at IS NULL ORDER BY m.started_at DESC LIMIT 1;
    EXIT WHEN mid IS NOT NULL OR clock_timestamp() > deadline;
    PERFORM pg_sleep(0.005);
  END LOOP;
  IF mid IS NULL THEN
    RAISE NOTICE 'END|no move';
    RETURN;
  END IF;
  LOOP
    LOOP
      SELECT step, lease_owner IS NOT NULL AND lease_until > clock_timestamp() INTO s, live
        FROM tenant_moves WHERE id = mid;
      EXIT WHEN live OR s IN ('cleanup_pending', 'done', 'aborted') OR cardinality(remaining) = 0
        OR clock_timestamp() > deadline;
      PERFORM pg_sleep(0.005);
    END LOOP;
    IF s IN ('cleanup_pending', 'done', 'aborted') OR cardinality(remaining) = 0
        OR clock_timestamp() > deadline THEN
      RAISE NOTICE 'END|%', s;
      RETURN;
    END IF;
    SELECT step, coalesce(lease_owner, ''), lease_until INTO s, owner, until
      FROM tenant_moves WHERE id = mid FOR UPDATE;
    LOOP
      PERFORM pg_stat_clear_snapshot();
      SELECT string_agg(coalesce(host(client_addr), ''), ',') INTO waiting FROM pg_stat_activity
        WHERE pg_backend_pid() = ANY (pg_blocking_pids(pid));
      EXIT WHEN waiting IS NOT NULL OR owner = '' OR until IS NULL OR until <= clock_timestamp()
        OR clock_timestamp() > deadline;
      PERFORM pg_sleep(0.005);
    END LOOP;
    IF waiting IS NOT NULL AND owner <> '' AND s = ANY (remaining) THEN
      n := n + 1;
      remaining := array_remove(remaining, s);
      RAISE NOTICE 'HIT|%|%|%|%', n, s, owner, waiting;
      PERFORM pg_advisory_lock($STEP_GATE_KEY + n);
      PERFORM pg_advisory_unlock($STEP_GATE_KEY + n);
      PERFORM pg_stat_clear_snapshot();
      PERFORM pg_terminate_backend(pid) FROM pg_stat_activity
        WHERE pg_backend_pid() = ANY (pg_blocking_pids(pid));
    END IF;
    COMMIT;
  END LOOP;
END
\$\$;
SQL
}

# stepper_steps STEPS: STEPS (space-separated online steps, ONLINE_STEPS) as comma-separated SQL
# literals; fails on a word that is not an online step (it is spliced into the stepper's SQL, and
# a misspelt step would only show up as `missed`).
stepper_steps() {
  local step literals=
  for step in $1; do
    [[ " $ONLINE_STEPS " == *" $step "* ]] || chaos_fail "not an online step: '$step'"
    literals+="'$step',"
  done
  [ -n "$literals" ] || chaos_fail "no step to kill in"
  echo "${literals%,}"
}

# start_stepper ORG STEPS SECONDS: starts the stepper for ORG's next unfinished move (start it
# before the move, so the move's first step is seen too), with STEPS (space-separated) to kill in
# within SECONDS.
start_stepper() {
  local steps n
  [[ $1 =~ ^[A-Za-z0-9._-]+$ ]] || chaos_fail "unexpected organization: '$1'"
  [[ $3 =~ ^[0-9]+$ ]] || chaos_fail "unexpected stepper time: '$3'"
  steps=$(stepper_steps "$2") || exit 1
  # shellcheck disable=SC2086 # one word per step
  n=$(set -- $2 && echo $#)
  STEP_OUT=$CHAOS_WORK/stepper.out
  STEP_SEEN=0
  rm -f "$CHAOS_WORK/gate.fifo" "$CHAOS_WORK/gate.out" "$CHAOS_WORK/stepper.fifo" "$STEP_OUT"
  mkfifo "$CHAOS_WORK/gate.fifo" "$CHAOS_WORK/stepper.fifo"
  catalog_session < "$CHAOS_WORK/gate.fifo" > "$CHAOS_WORK/gate.out" 2>&1 &
  STEP_GATE_PID=$!
  exec 8> "$CHAOS_WORK/gate.fifo"
  echo "SELECT count(pg_advisory_lock($STEP_GATE_KEY + n)) FROM generate_series(1, $n) n;" >&8
  chaos_until 60 test -s "$CHAOS_WORK/gate.out" || chaos_fail "the stepper's gates are not locked"
  catalog_session < "$CHAOS_WORK/stepper.fifo" > "$STEP_OUT" 2>&1 8>&- &
  STEP_PID=$!
  exec 7> "$CHAOS_WORK/stepper.fifo"
  stepper_sql "$1" "$steps" "$3" >&7
}

STEPPER_LINE='^(NOTICE: +(HIT|END)\||ERROR:)'

stepper_said() {
  [ "$(grep -cE "$STEPPER_LINE" "$STEP_OUT")" -gt "$STEP_SEEN" ]
}

# next_hit SECONDS: waits up to SECONDS for the stepper's next line and sets STEP_LINE to it
# (`HIT|…`, `END|…` or `ERROR: …`; empty when the time ran out).
next_hit() {
  STEP_LINE=
  chaos_until "$1" stepper_said || return 0
  STEP_SEEN=$((STEP_SEEN + 1))
  # shellcheck disable=SC2034 # read by mover_kill_online.sh
  STEP_LINE=$(grep -E "$STEPPER_LINE" "$STEP_OUT" | sed -n "${STEP_SEEN}p" | sed -E 's/^NOTICE: +//')
}

# open_gate N: lets the stepper go on after its Nth hit.
open_gate() {
  [[ $1 =~ ^[0-9]+$ ]] || chaos_fail "unexpected gate: '$1'"
  echo "SELECT pg_advisory_unlock($STEP_GATE_KEY + $1);" >&8
}

# stop_stepper: ends both sessions (the gates open as the gate session ends, and the stepper's
# transaction rolls back as its session ends) and appends what the stepper printed to STEP_LOG.
# Both ends are closed before either session is waited for.
stop_stepper() {
  exec 7>&- 8>&-
  wait "$STEP_PID" 2> /dev/null || true
  wait "$STEP_GATE_PID" 2> /dev/null || true
  cat "$STEP_OUT" >> "${STEP_LOG:-/dev/null}"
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

# REPLICATION_STATE_SQL: what a shard server's move replication is doing, one labelled row each:
# subscriptions, their tables' sync states, their workers, and the moves' slots.
REPLICATION_STATE_SQL="SELECT 'subscription', subname::text, subenabled::text FROM pg_subscription
UNION ALL SELECT 'table', srrelid::regclass::text, srsubstate::text FROM pg_subscription_rel
UNION ALL SELECT 'worker', coalesce(relid::regclass::text, 'apply'), coalesce(received_lsn::text, '')
  || ' ' || coalesce(last_msg_receipt_time::text, '') FROM pg_stat_subscription
UNION ALL SELECT 'slot', slot_name::text, active::text || ' ' || coalesce(wal_status, '') || ' '
  || coalesce(pg_size_pretty(pg_wal_lsn_diff(pg_current_wal_lsn(), restart_lsn)), '')
  FROM pg_replication_slots WHERE slot_name LIKE 'rd\\_move\\_%' OR slot_name LIKE 'pg\\_%\\_sync\\_%'"

# replication_state OUT: REPLICATION_STATE_SQL on both shards into OUT (`shard<TAB>row`), to
# tell why a move did not rest.
replication_state() {
  local shard row
  for shard in s0 s1; do
    psql_in "$(shard_pod "$shard")" rustdrive <<< "$REPLICATION_STATE_SQL" 2>&1 |
      while IFS= read -r row; do printf '%s\t%s\n' "$shard" "$row"; done
  done > "$1" || true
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

# audit_report OUT ORG: audit verify for every organization (client.sh) into OUT/audit.tsv, judged;
# ORG, the organization the scenario moved, must be among them.
audit_report() {
  : > "$CHAOS_OUT/audit.txt"
  audit_results > "$1/audit.tsv" || chaos_log "listing or verifying the tenants failed"
  cp "$CHAOS_OUT/audit.txt" "$1/" 2> /dev/null || true
  python3 -I "$chaos_dir/verdict.py" audit --results "$1/audit.tsv" --expect "$2" --out "$1/audit.json" || true
}
