#!/usr/bin/env bash
# A small Rustdrive cluster on this machine for the load tests: NODES API nodes (2 by default)
# behind a round-robin TCP balancer (lb.py), on Postgres and an S3 store such as the compose
# stack's, with tokens from the `test_issuer` example (no Pyloros; tests/events/lib.sh does the
# setup). It runs COMMAND with the cluster's settings in its environment, then stops everything
# and drops the database it created.
#
#   cargo build --release -p rustdrive --bin rustdrive --example test_issuer
#   loadtest/local/cluster.sh [-n NODES] -- COMMAND [ARGS...]
#
# Needs LOADTEST_ADMIN_DATABASE_URL (a role that may create databases; a database of its own is
# created and dropped) and LOADTEST_BLOB_ENDPOINT (an S3 store with access key `rustdrive` and
# secret `rustdrive-dev-secret`). LOADTEST_BIN_DIR is where the binaries are (target/release).
#
# Each node runs under a supervisor that restarts it when it dies, as a Deployment would, so
# LOADTEST_KILL_CMD (SIGKILL to every API node) is a node restart. COMMAND sees:
#   LOADTEST_URL         the balancer's URL
#   LOADTEST_NODE_URLS   the nodes' URLs, comma-separated
#   LOADTEST_TOKEN_FILE  a member's access token (also in RUSTDRIVE_TOKEN)
#   LOADTEST_KILL_CMD    kills every API node; their supervisors restart them
#   LOADTEST_RUSTDRIVE   the rustdrive binary, for loadtest/seed/seed.py
# Needs bash, curl, jq, openssl, psql and python3.
set -euo pipefail

nodes=2
while getopts "n:" opt; do
  case $opt in
    n) nodes=$OPTARG ;;
    *) exit 64 ;;
  esac
done
shift $((OPTIND - 1))
[ "${1:-}" = "--" ] && shift
if [ "$#" -eq 0 ]; then
  echo "usage: $0 [-n NODES] -- COMMAND [ARGS...]" >&2
  exit 64
fi

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
root=$(cd "$here/../.." && pwd)
admin_url=${LOADTEST_ADMIN_DATABASE_URL:?set LOADTEST_ADMIN_DATABASE_URL}
: "${LOADTEST_BLOB_ENDPOINT:?set LOADTEST_BLOB_ENDPOINT}"
bin_dir=${LOADTEST_BIN_DIR:-$root/target/release}
for binary in "$bin_dir/rustdrive" "$bin_dir/examples/test_issuer"; do
  [ -x "$binary" ] || { echo "missing $binary: build it first (see the header)" >&2; exit 1; }
done

free_port() {
  python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])'
}

database="rd_loadtest_$(date +%s)_$$"
export EVENTS_DATABASE_URL="${admin_url%/*}/$database"
export EVENTS_BLOB_ENDPOINT=$LOADTEST_BLOB_ENDPOINT EVENTS_BIN_DIR=$bin_dir
EVENTS_ISSUER_PORT=$(free_port)
export EVENTS_ISSUER_PORT
# shellcheck source=tests/events/lib.sh disable=SC1091
. "$root/tests/events/lib.sh"

# A copy under a name of its own, so the kill command stops this cluster's nodes only.
# shellcheck disable=SC2154 # events_work is set by tests/events/lib.sh
events_server=$events_work/rustdrive-loadtest
cp "$bin_dir/rustdrive" "$events_server"

# shellcheck disable=SC2317,SC2329 # the EXIT trap runs it (SC2317 before shellcheck 0.11)
loadtest_cleanup() {
  local status=$?
  touch "$events_work/stopping"
  pkill -TERM -f "$events_server serve" 2>/dev/null || true
  sleep 1
  psql -q "$admin_url" -c "DROP DATABASE IF EXISTS $database WITH (FORCE)" >/dev/null 2>&1 || true
  (exit "$status")
  events_cleanup
}
trap loadtest_cleanup EXIT

psql -q "$admin_url" -c "CREATE DATABASE $database" >/dev/null
events_setup

# supervise NAME PORT METRICS_PORT: serves an API node, again whenever it dies.
supervise() {
  local name=$1 port=$2 metrics=$3
  until [ -e "$events_work/stopping" ]; do
    env RUSTDRIVE_DATABASE__URL="$(events_url_with_app_name "$EVENTS_DATABASE_URL" "$name")" \
      RUSTDRIVE_API__LISTEN="127.0.0.1:$port" \
      RUSTDRIVE_OBSERVABILITY__METRICS_ADDR="127.0.0.1:$metrics" \
      "$events_server" serve --role api 2>> "$events_work/$name.log" || true
    sleep 0.5
  done
}

backends=()
urls=()
for i in $(seq 1 "$nodes"); do
  port=$(free_port)
  supervise "api-$i" "$port" "$(free_port)" &
  events_pids+=($!)
  events_wait 60 "api-$i to be ready" curl -fs -m 2 -o /dev/null "http://127.0.0.1:$port/readyz"
  backends+=("127.0.0.1:$port")
  urls+=("http://127.0.0.1:$port")
done

lb_port=$(free_port)
python3 "$here/lb.py" --listen "127.0.0.1:$lb_port" "${backends[@]}" 2> "$events_work/lb.log" &
events_pids+=($!)
events_wait 30 "the balancer" curl -fs -m 2 -o /dev/null "http://127.0.0.1:$lb_port/readyz"

LOADTEST_URL="http://127.0.0.1:$lb_port"
LOADTEST_NODE_URLS=$(IFS=,; echo "${urls[*]}")
LOADTEST_TOKEN_FILE=$events_work/token
LOADTEST_KILL_CMD=$events_work/kill-api-nodes
printf '#!/bin/sh\nexec pkill -KILL -f "%s serve"\n' "$events_server" > "$LOADTEST_KILL_CMD"
chmod +x "$LOADTEST_KILL_CMD"
LOADTEST_RUSTDRIVE=$bin_dir/rustdrive
export LOADTEST_URL LOADTEST_NODE_URLS LOADTEST_TOKEN_FILE LOADTEST_KILL_CMD LOADTEST_RUSTDRIVE
echo "cluster: $nodes API nodes behind $LOADTEST_URL" >&2

set +e
"$@"
status=$?
set -e
exit "$status"
