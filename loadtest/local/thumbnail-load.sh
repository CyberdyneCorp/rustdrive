#!/usr/bin/env bash
# What thumbnails cost the rest of the system (thumbnails task 6.2, design TH13).
#
#   cargo build --release -p rustdrive --bin rustdrive --example test_issuer   # with the module:
#     RUSTDRIVE_THUMBNAIL_MODULE set (docs/thumbnails.md, "Building"), or nothing is decoded
#   loadtest/local/thumbnail-load.sh uploads OUT [ROUNDS]
#   loadtest/local/thumbnail-load.sh grid OUT [ROUNDS]
#
# uploads: 200 concurrent uploads of 16 KiB files named .jpg (loadtest/k6/quota_uploads.js with
#   loadtest/thresholds/thumbnails.json), thumbnails.enabled true ("on") and false ("off"), ROUNDS
#   times each (5 by default) in alternating order, each on a fresh cluster and database
#   (cluster.sh). compare_overhead.py fails when the median p95 "on" is more than 2 % above "off".
# grid: per round, a fresh database and one `serve --role api,worker` node (the small
#   installation's process) with clamd scanning file-request uploads and a webhook delivering every
#   event to tests/events/receiver.py; 500 copies of LOADTEST_PHOTO are seeded, then two windows
#   of LOADTEST_WINDOW_SECONDS (180 by default) of background load run in alternating order:
#   "baseline", and "grid", in which the photos' folder is opened (thumbnail_grid.py). A trigger
#   on `jobs` records when each attempt is claimed, so the wait of every job (claim minus
#   `run_at`) is known per kind; thumbnail_grid.py summarize fails when another kind's median p95
#   wait is longer during the grid than without it, or a picture was not made.
#
# Needs what cluster.sh needs (LOADTEST_ADMIN_DATABASE_URL, LOADTEST_BLOB_ENDPOINT,
# LOADTEST_BIN_DIR), k6 on PATH for `uploads`, and for `grid` LOADTEST_PHOTO (a JPEG) and
# LOADTEST_CLAMD_ADDR (scripts/start_test_clamd.sh starts one). OUT gets every run's report and
# report.json. Exits nonzero when a criterion fails.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
root=$(cd "$here/../.." && pwd)

usage() {
  echo "usage: $0 uploads|grid OUT [ROUNDS]" >&2
  exit 64
}

free_port() {
  python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])'
}

# uploads OUT ROUNDS
uploads() {
  local out=$1 rounds=$2 round mode modes
  echo '{}' > "$out/seed.json"
  for round in $(seq 1 "$rounds"); do
    # Alternating which goes first, so a machine that slows down or speeds up favours neither.
    if [ $((round % 2)) -eq 1 ]; then modes=(off on); else modes=(on off); fi
    for mode in "${modes[@]}"; do
      echo "=== round $round, thumbnails $mode" >&2
      local enabled=true
      [ "$mode" = on ] || enabled=false
      # A failed run is kept, with the nodes' warnings, and fails the report: the other runs go on.
      # shellcheck disable=SC2016 # expanded by the inner shell
      RUSTDRIVE_THUMBNAILS__ENABLED=$enabled "$here/cluster.sh" -- env \
        LOADTEST_SEED="$out/seed.json" LOADTEST_THRESHOLDS="$here/../thresholds/thumbnails.json" \
        LOADTEST_SUMMARY="$out/$mode-$round.json" WARNINGS="$out/$mode-$round-warnings.log" \
        bash -c 'k6 run --quiet "$1"; status=$?
          grep -h -E "WARN|ERROR" "$(dirname "$LOADTEST_KILL_CMD")"/api-*.log > "$WARNINGS"
          exit "$status"' k6 "$here/../k6/quota_uploads.js" || true
    done
  done
  python3 -I "$here/../k6/lib/compare_overhead.py" --limit-percent 2 --out "$out/report.json" \
    --off "$out"/off-*.json --on "$out"/on-*.json
}

# The claim of every job attempt, recorded by the database itself: `jobs` keeps no claim time.
CLAIMS_SQL="
CREATE TABLE loadtest_job_claims (kind text, run_at timestamptz, claimed_at timestamptz);
CREATE FUNCTION loadtest_job_claimed() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER AS \$\$
BEGIN
  INSERT INTO loadtest_job_claims VALUES (NEW.kind, NEW.run_at, clock_timestamp());
  RETURN NEW;
END \$\$;
CREATE TRIGGER loadtest_job_claimed AFTER UPDATE OF state ON jobs FOR EACH ROW
  WHEN (NEW.state = 'running' AND OLD.state <> 'running') EXECUTE FUNCTION loadtest_job_claimed();
"

# waits_sql START END: each kind's waits, in seconds, for the jobs due in the window.
waits_sql() {
  cat <<SQL
SELECT coalesce(json_agg(r ORDER BY r.kind), '[]') FROM (
  SELECT kind, count(*) AS jobs,
         round(percentile_cont(0.5) WITHIN GROUP (ORDER BY w)::numeric, 3) AS p50,
         round(percentile_cont(0.95) WITHIN GROUP (ORDER BY w)::numeric, 3) AS p95,
         round(max(w)::numeric, 3) AS max
  FROM (SELECT kind, extract(epoch FROM claimed_at - run_at) AS w FROM loadtest_job_claims
        WHERE run_at >= to_timestamp($1) AND run_at < to_timestamp($2)) AS claims
  GROUP BY kind) AS r
SQL
}

# grid_round OUT ROUND: one round on a fresh database (a process of its own: lib.sh's cleanup
# ends it).
grid_round() {
  local out=$1 round=$2
  : "${LOADTEST_PHOTO:?set LOADTEST_PHOTO}" "${LOADTEST_CLAMD_ADDR:?set LOADTEST_CLAMD_ADDR}"
  # Not local: the EXIT trap reads them after the function returned.
  admin_url=${LOADTEST_ADMIN_DATABASE_URL:?set LOADTEST_ADMIN_DATABASE_URL}
  database="rd_thumbload_$(date +%s)_$$"
  export EVENTS_DATABASE_URL="${admin_url%/*}/$database"
  export EVENTS_BLOB_ENDPOINT=${LOADTEST_BLOB_ENDPOINT:?set LOADTEST_BLOB_ENDPOINT}
  export EVENTS_BIN_DIR=${LOADTEST_BIN_DIR:-$root/target/release}
  EVENTS_ISSUER_PORT=$(free_port)
  export EVENTS_ISSUER_PORT
  # shellcheck source=tests/events/lib.sh disable=SC1091
  . "$root/tests/events/lib.sh"
  # shellcheck disable=SC2317,SC2329 # the EXIT trap runs it
  round_cleanup() {
    local status=$?
    for pid in "${events_pids[@]}"; do
      if kill "$pid" 2>/dev/null; then wait "$pid" 2>/dev/null || true; fi
    done
    psql -q "$admin_url" -c "DROP DATABASE IF EXISTS $database WITH (FORCE)" >/dev/null 2>&1 || true
    (exit "$status")
    events_cleanup
  }
  trap round_cleanup EXIT
  psql -q "$admin_url" -c "CREATE DATABASE $database" >/dev/null
  events_setup
  psql -q "$EVENTS_DATABASE_URL" -v ON_ERROR_STOP=1 -c "$CLAIMS_SQL" >/dev/null

  local receiver_port api_port api
  receiver_port=$(free_port)
  # shellcheck disable=SC2154 # events_work is set by tests/events/lib.sh
  python3 -I "$root/tests/events/receiver.py" "$receiver_port" 2> "$events_work/receiver.log" &
  events_pids+=($!)
  events_wait 30 "the receiver" curl -fs -m 2 -o /dev/null "http://127.0.0.1:$receiver_port/deliveries"
  api_port=$(free_port)
  api="http://127.0.0.1:$api_port"
  events_serve load api,worker "$api_port" "$(free_port)" \
    RUSTDRIVE_THUMBNAILS__ENABLED=true \
    RUSTDRIVE_VIRUS_SCAN__BACKEND=clamav RUSTDRIVE_VIRUS_SCAN__ALLOW_FAKE=false \
    RUSTDRIVE_VIRUS_SCAN__CLAMD_ADDR="$LOADTEST_CLAMD_ADDR" \
    RUSTDRIVE_VIRUS_SCAN__MAX_STREAM_BYTES=20971520 RUSTDRIVE_FILE_REQUESTS__MAX_FILE_BYTES=20971520 \
    RUSTDRIVE_FILE_REQUESTS__UPLOADS_PER_MINUTE=10000 \
    RUSTDRIVE_FILE_REQUESTS__REQUEST_UPLOADS_PER_MINUTE=10000 \
    RUSTDRIVE_EGRESS__ALLOW_HTTP=true RUSTDRIVE_EGRESS__ALLOW_PRIVATE_TARGETS=true \
    RUSTDRIVE_WEBHOOKS__DISPATCH_INTERVAL_MS=200

  local created token_file=$events_work/admin-token
  created=$(curl -fsS -H "Authorization: Bearer $RUSTDRIVE_ADMIN_TOKEN" \
    -H 'Content-Type: application/json' \
    -d "{\"targetUrl\": \"http://127.0.0.1:$receiver_port/rustdrive\"}" "$api/v1/webhooks")
  jq -r .secret <<< "$created" | curl -fsS -X PUT --data-binary @- \
    "http://127.0.0.1:$receiver_port/secret"

  python3 -I "$here/thumbnail_grid.py" seed --api "$api" --token-file "$token_file" \
    --photo "$LOADTEST_PHOTO" --count 500 --state "$events_work/state.json"
  queue_idle() {
    [ "$(psql -XAtq "$EVENTS_DATABASE_URL" -c \
      "SELECT count(*) FROM jobs WHERE state IN ('queued', 'running')")" = 0 ]
  }
  local modes mode
  if [ $((round % 2)) -eq 1 ]; then modes=(baseline grid); else modes=(grid baseline); fi
  for mode in "${modes[@]}"; do
    events_wait 900 "an idle queue" queue_idle
    echo "=== round $round, $mode" >&2
    python3 -I "$here/thumbnail_grid.py" window --api "$api" --token-file "$token_file" \
      --state "$events_work/state.json" --mode "$mode" \
      --seconds "${LOADTEST_WINDOW_SECONDS:-180}" --out "$out/window-$mode-$round.json"
    events_wait 900 "an idle queue" queue_idle
    local start end
    start=$(jq -r .start "$out/window-$mode-$round.json")
    end=$(jq -r .end "$out/window-$mode-$round.json")
    psql -XAtq "$EVENTS_DATABASE_URL" -c "$(waits_sql "$start" "$end")" > "$out/waits-$mode-$round.json"
  done
  psql -XAtq "$EVENTS_DATABASE_URL" -c "\\copy (SELECT kind, run_at, claimed_at FROM loadtest_job_claims ORDER BY claimed_at) TO '$out/claims-$round.csv' CSV HEADER"
  # The node's warnings and errors, for a round that went wrong.
  grep -E 'WARN|ERROR' "$events_work/load.log" > "$out/node-warnings-$round.log" || true
  local refused
  refused=$(curl -fsS "http://127.0.0.1:$receiver_port/deliveries" | jq .refused)
  [ "$refused" = 0 ] || events_fail "the receiver refused $refused deliveries"
}

if [ "$#" -lt 2 ] || [ "$#" -gt 3 ]; then usage; fi
command=$1
mkdir -p "$2"
out=$(cd "$2" && pwd)
rounds=${3:-5}
case $command in
  uploads) uploads "$out" "$rounds" ;;
  grid)
    for round in $(seq 1 "$rounds"); do bash "$0" grid-round "$out" "$round"; done
    python3 -I "$here/thumbnail_grid.py" summarize "$out"
    ;;
  grid-round) grid_round "$out" "$rounds" ;;
  *) usage ;;
esac
