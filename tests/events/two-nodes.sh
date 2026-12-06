#!/usr/bin/env bash
# Two api nodes on one database (phase 5, task 1.5): a client streaming /v1/changes/watch from
# node A receives the changes committed on node B within 2 s, and each served node holds a single
# LISTEN backend for all its callers (unit of work, decision cache, credential follower and the
# change streams' WatchHub), counted in pg_stat_activity by the node's application_name.
#
#   cargo build -p rustdrive --bin rustdrive --example test_issuer
#   EVENTS_DATABASE_URL=postgres://rustdrive:rustdrive@127.0.0.1:5432/rustdrive \
#   EVENTS_BLOB_ENDPOINT=http://127.0.0.1:9000 tests/events/two-nodes.sh
#
# Needs psql besides lib.sh's tools. Ports: EVENTS_NODE_A_PORT (18301), EVENTS_NODE_B_PORT
# (18302); metrics on 18311 and 18312.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=tests/events/lib.sh
. "$here/lib.sh"
command -v psql > /dev/null || events_fail "psql not found"
port_a=${EVENTS_NODE_A_PORT:-18301}
port_b=${EVENTS_NODE_B_PORT:-18302}
node_a="http://127.0.0.1:$port_a"
node_b="http://127.0.0.1:$port_b"

events_setup
events_serve events-node-a api "$port_a" 18311
events_serve events-node-b api "$port_b" 18312
root=$(events_personal_root "$RUSTDRIVE_TOKEN" "$node_b")

# listeners NAME: the node's backends that last ran LISTEN (a listener runs nothing else).
listeners() {
  psql "$EVENTS_DATABASE_URL" -XAtq -c "SELECT count(*) FROM pg_stat_activity
    WHERE application_name = '$1' AND query ILIKE 'LISTEN%'"
}

# Two more streams on node A and one on node B: a node's listener opens on its first
# subscription, and every later caller shares it.
extra_stream() {
  curl -sN -m 120 -H "Authorization: Bearer $RUSTDRIVE_TOKEN" "$1/v1/changes/watch" \
    > "$events_work/stream-$2.txt" 2> /dev/null &
  events_pids+=($!)
}
extra_stream "$node_a" a1
extra_stream "$node_a" a2
extra_stream "$node_b" b1

python3 -I "$here/sse_probe.py" --watch "$node_a" --commit "$node_b" \
  --token "$RUSTDRIVE_TOKEN" --root "$root" --rounds 5 --deadline 2

for stream in a1 a2 b1; do
  grep -q '^retry:' "$events_work/stream-$stream.txt" || events_fail "stream $stream did not open"
done
for node in events-node-a events-node-b; do
  count=$(listeners "$node")
  [ "$count" = 1 ] || events_fail "$node holds $count LISTEN backends, expected 1"
  echo "$node holds one LISTEN backend"
done
echo "two-node change stream passed"
