#!/usr/bin/env bash
# `rustdrive admin tenant move|move-status|move-abort` end to end on two shards (phase 8, task
# 6.8; docs/ops/sharding/moves.md). Rustdrive runs on the runner against deploy/compose.shards.yaml:
# a catalog server, two shard servers and RustFS. The `test_issuer` example signs the tokens and
# answers the role read in place of Pyloros (tests/events/lib.sh), so no secret is needed.
#
# 1. `migrate`, `admin catalog init` and `admin shard add s1` set up the catalog and both shard
#    identities; nodes then serve both shards (an api node, a worker node).
# 2. Organization A, pre-placed on s0, is created through the API with three files and a webhook.
#    `authz.backend` stays `postgres`, so A's relationship outbox entries stay pending: the move
#    carries them over instead of waiting for them. `admin tenant move --org A --to s1` runs in
#    the background while `move-status` is polled until the move cut over (an abort fails the
#    script at once, naming its error); the command exits 0, or 1 when a worker's mover holds
#    the move. A is served by s1 at epoch 2 (catalog and both shards' residency), its pending
#    outbox entries are there in order, its files download with their SHA-256 there, and a
#    file created after the move is delivered by the webhook; no event is delivered twice.
# 3. Organization B, on s0, gets a webhook and a file while the worker is stopped, so its move
#    stays in `draining`: its events wait for the dispatcher, which the script checks on s0.
#    While fenced, B reads, but an upload and a folder creation get 503 `tenant_moving` with
#    `Retry-After`. `move-abort` records the abort (exit 1: the move command holds the move),
#    the move command carries it out and exits 1, `move-status` shows `aborted`, s1 holds no
#    row of B in any table, and B is served by s0 again: it downloads its files and writes.
#    Nothing was copied before the abort: the purge of copied rows is covered by
#    crates/adapters/postgres/tests/tenant_copy.rs and crates/bin/rustdrive/tests/tenant_move.rs.
#
#   docker compose -p rustdrive-shards -f deploy/compose.shards.yaml up -d --wait
#   cargo build -p rustdrive --bin rustdrive --example test_issuer
#   tests/sharding/move-cli.sh
#
# SHARDS_CATALOG_URL, SHARDS_S0_URL, SHARDS_S1_URL (superuser logins on empty databases) and
# SHARDS_BLOB_ENDPOINT default to the compose file's ports. Needs psql besides lib.sh's tools.
# Ports: api 18401, receiver 18402, issuer 18403, metrics 18411 and 18412.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=tests/events/lib.sh
. "$here/../events/lib.sh"
command -v psql > /dev/null || events_fail "psql not found"
catalog_url=${SHARDS_CATALOG_URL:-postgres://rustdrive:rustdrive@127.0.0.1:25462/rustdrive}
s0_url=${SHARDS_S0_URL:-postgres://rustdrive:rustdrive@127.0.0.1:25463/rustdrive}
s1_url=${SHARDS_S1_URL:-postgres://rustdrive:rustdrive@127.0.0.1:25464/rustdrive}
blob=${SHARDS_BLOB_ENDPOINT:-http://127.0.0.1:29300}
api="http://127.0.0.1:18401"
receiver="http://127.0.0.1:18402"
issuer_port=18403
org_a="move-a-$(date +%s)-$$"
org_b="move-b-$(date +%s)-$$"

# rustdrive ARGS...: the binary with the shared configuration, its log in $events_work/cli.log.
rustdrive() {
  "$events_server" "$@" 2>> "$events_work/cli.log"
}

# expect_in WHAT NEEDLE TEXT: TEXT contains NEEDLE.
expect_in() {
  grep -qF -- "$2" <<< "$3" || events_fail "$1: expected \"$2\" in: $3"
}

# sql URL QUERY: one value.
sql() {
  psql "$1" -XAtq -v ON_ERROR_STOP=1 -c "$2"
}

# tenant_of ORG: the organization's tenant ID, from the catalog.
tenant_of() {
  sql "$catalog_url" "SELECT tenant_id FROM rustdrive_catalog.tenant_placements
    WHERE org_id = '$1'"
}

# residency URL TENANT: `state epoch` of the tenant on the shard.
residency() {
  sql "$1" "SELECT state || ' ' || epoch FROM tenant_residency WHERE tenant_id = '$2'"
}

# placement ORG: `shard epoch state` from the catalog.
placement() {
  sql "$catalog_url" "SELECT shard_id || ' ' || epoch || ' ' || state
    FROM rustdrive_catalog.tenant_placements WHERE org_id = '$1'"
}

# upload TOKEN PARENT NAME FILE: the new file's ID.
upload() {
  curl -fsS -H "Authorization: Bearer $1" -H 'Content-Type: application/octet-stream' \
    --data-binary "@$4" "$api/v1/files?uploadType=media&parentId=$2&name=$3" | jq -r .id
}

# expect_download TOKEN FILE_ID LOCAL: the file downloads with LOCAL's SHA-256.
expect_download() {
  local got want
  got=$(curl -fsS -H "Authorization: Bearer $1" "$api/v1/files/$2/content" | sha256sum | cut -d' ' -f1)
  want=$(sha256sum "$3" | cut -d' ' -f1)
  [ "$got" = "$want" ] || events_fail "file $2 downloaded with SHA-256 $got, expected $want"
}

# move_step ORG: the step `move-status` reports.
move_step() {
  rustdrive admin tenant move-status --org "$1" | sed -n 's/^step: //p'
}

# wait_step ORG SECONDS STEP...: waits until the move's step is one of STEP; an aborted move
# fails at once with its status (unless `aborted` is wanted), a slow one after SECONDS.
wait_step() {
  local org=$1 deadline=$((SECONDS + $2)) step want
  shift 2
  while :; do
    step=$(move_step "$org")
    for want in "$@"; do [ "$step" = "$want" ] && return 0; done
    if [ "$step" = aborted ]; then
      events_fail "the move of $org aborted: $(rustdrive admin tenant move-status --org "$org")"
    fi
    [ "$SECONDS" -lt "$deadline" ] || events_fail "the move of $org is still at '$step' after $2 s"
    sleep 1
  done
}

# tenant_rows URL TENANT: `table count` for every table of the shard holding rows of the tenant
# (its residency row aside).
tenant_rows() {
  local union
  union=$(sql "$1" "SELECT string_agg(format(
        'SELECT %L, count(*) FROM %I WHERE %I = %L HAVING count(*) > 0',
        c.table_name, c.table_name, c.column_name, '$2'), ' UNION ALL ')
    FROM information_schema.columns c
    JOIN information_schema.tables t USING (table_schema, table_name)
    WHERE c.table_schema = 'public' AND t.table_type = 'BASE TABLE'
      AND ((c.column_name = 'tenant_id' AND c.table_name <> 'tenant_residency')
           OR (c.table_name = 'tenants' AND c.column_name = 'id'))")
  psql "$1" -XAtq -F ' ' -v ON_ERROR_STOP=1 -c "$union"
}

# pending_outbox URL TENANT: the payloads of the tenant's pending outbox entries, in order.
pending_outbox() {
  sql "$1" "SELECT payload::text FROM relationship_outbox
    WHERE tenant_id = '$2' AND state = 'pending' ORDER BY id"
}

# expect_moving WHAT STATUS HEADERS BODY: a fenced write's answer: 503 `tenant_moving` with
# `Retry-After`.
expect_moving() {
  [ "$2" = 503 ] || events_fail "$1 answered $2: $(cat "$4")"
  jq -e '.code == "tenant_moving"' "$4" > /dev/null || events_fail "$1: $(cat "$4")"
  grep -qi '^retry-after: *[0-9]' "$3" || events_fail "$1 without Retry-After: $(cat "$3")"
}

# serve NAME ROLES METRICS_PORT [VAR=VALUE...]: `serve --role ROLES`, waiting for /readyz on
# the observability listener.
serve() {
  local name=$1 roles=$2 metrics=$3
  shift 3
  env RUSTDRIVE_OBSERVABILITY__METRICS_ADDR="127.0.0.1:$metrics" "$@" \
    "$events_server" serve --role "$roles" 2> "$events_work/$name.log" &
  events_pids+=($!)
  events_wait 60 "$name to be ready" curl -fs -m 2 -o /dev/null "http://127.0.0.1:$metrics/readyz"
}

echo "=== the issuer, the receiver and the shared configuration"
TEST_ISSUER_ADMIN=$(events_uuid) "$events_bin_dir/examples/test_issuer" "127.0.0.1:$issuer_port" \
  "$events_work/member-token" "$org_a" "$events_work/token-a" "$org_b" "$events_work/token-b" &
events_pids+=($!)
events_wait 30 "the test issuer" test -s "$events_work/member-token"
token_a=$(cat "$events_work/token-a")
token_b=$(cat "$events_work/token-b")
python3 -I "$here/../events/receiver.py" 18402 2> "$events_work/receiver.log" &
events_pids+=($!)
events_wait 30 "the receiver" curl -fs -m 2 -o /dev/null "$receiver/deliveries"

openssl rand -hex 32 > "$events_work/master.key"
chmod 600 "$events_work/master.key"
export RUSTDRIVE_DATABASE__CATALOG__URL=$catalog_url RUSTDRIVE_DATABASE__SHARDS__S0__URL=$s0_url
export RUSTDRIVE_BLOB__ENDPOINT=$blob RUSTDRIVE_BLOB__ALLOW_HTTP=true RUSTDRIVE_BLOB__BUCKET=rustdrive
export RUSTDRIVE_BLOB__ACCESS_KEY_ID=rustdrive RUSTDRIVE_BLOB__SECRET_ACCESS_KEY=rustdrive-dev-secret
export RUSTDRIVE_IDENTITY__ISSUER="http://127.0.0.1:$issuer_port"
# Must match crates/bin/rustdrive/tests/support/issuer.rs (AUDIENCE, ROLES_CLIENT).
export RUSTDRIVE_IDENTITY__AUDIENCE=rustdrive-api RUSTDRIVE_IDENTITY__ROLES_CLIENT_ID=rustdrive-test
export RUSTDRIVE_AUTHZ__PYLOROS__URL="http://127.0.0.1:$issuer_port"
export RUSTDRIVE_AUTHZ__PYLOROS__CLIENT_ID=shards RUSTDRIVE_AUTHZ__PYLOROS__CLIENT_SECRET=shards
export RUSTDRIVE_KMS__LOCAL_KEY_FILE=$events_work/master.key
RUSTDRIVE_API__SIGNING_KEY=$(openssl rand -hex 32)
export RUSTDRIVE_API__SIGNING_KEY
export RUSTDRIVE_VIRUS_SCAN__BACKEND=fake RUSTDRIVE_VIRUS_SCAN__ALLOW_FAKE=true
# The receiver is local (decision C5 allows the development overrides for it).
export RUSTDRIVE_EGRESS__ALLOW_HTTP=true RUSTDRIVE_EGRESS__ALLOW_PRIVATE_TARGETS=true
export RUSTDRIVE_WEBHOOKS__DISPATCH_INTERVAL_MS=200 RUSTDRIVE_JOBS__POLL_INTERVAL_MS=200
export RUSTDRIVE_SHUTDOWN__READINESS_GRACE_SECONDS=0

echo "=== catalog init with s0, then shard add s1"
rustdrive migrate > /dev/null || events_fail "migrate failed"
init=$(rustdrive admin catalog init) || events_fail "catalog init failed"
expect_in "catalog init" "shard s0: identity written, registered" "$init"
printf '%s' "$s1_url" > "$events_work/s1-url"
chmod 600 "$events_work/s1-url"
added=$(rustdrive admin shard add s1 --url-file "$events_work/s1-url") || events_fail "shard add failed"
expect_in "shard add" "shard s1:" "$added"
expect_in "shard add" "identity written, registered" "$added"
export RUSTDRIVE_DATABASE__SHARDS__S1__URL=$s1_url
listed=$(rustdrive admin shard list)
grep -Eq '^s0 +active' <<< "$listed" || events_fail "shard list: $listed"
grep -Eq '^s1 +active' <<< "$listed" || events_fail "shard list: $listed"
[ "$(sql "$s1_url" "SELECT value FROM schema_meta WHERE key = 'shard_id'")" = s1 ] ||
  events_fail "s1 carries no identity"
for org in "$org_a" "$org_b"; do
  rustdrive admin tenant place --org "$org" --shard s0 > /dev/null || events_fail "place $org"
done

serve shards-api api 18411 RUSTDRIVE_API__LISTEN=127.0.0.1:18401
serve shards-worker worker 18412
worker_pid=$!

echo "=== organization A on s0: three files and a webhook"
root_a=$(events_personal_root "$token_a" "$api")
[ "$(placement "$org_a")" = "s0 1 active" ] || events_fail "A placed $(placement "$org_a")"
tenant_a=$(tenant_of "$org_a")
created=$(curl -fsS -H "Authorization: Bearer $token_a" -H 'Content-Type: application/json' \
  -d "{\"targetUrl\": \"$receiver/rustdrive\", \"filter\": {\"kinds\": [\"file.created\"]}}" \
  "$api/v1/webhooks")
jq -r .secret <<< "$created" | curl -fsS -X PUT --data-binary @- "$receiver/secret"
head -c 1048576 /dev/urandom > "$events_work/a1.bin"
printf 'notes of A\n' > "$events_work/a2.txt"
head -c 70000 /dev/urandom > "$events_work/a3.bin"
files_a=()
for name in a1.bin a2.txt a3.bin; do
  files_a+=("$(upload "$token_a" "$root_a" "$name" "$events_work/$name")")
done

# delivered FILE_ID: the receiver verified a `file.created` of the file.
delivered() {
  curl -fsS "$receiver/deliveries" |
    jq -e --arg f "$1" '.verified | any(.type == "file.created" and .fileId == $f)' > /dev/null
}
for id in "${files_a[@]}"; do events_wait 30 "the delivery of $id" delivered "$id"; done
outbox_a=$(pending_outbox "$s0_url" "$tenant_a")
[ -n "$outbox_a" ] || events_fail "A has no pending outbox entry to carry over"

echo "=== move A to s1, following it with move-status"
rustdrive admin tenant move --org "$org_a" --to s1 > "$events_work/move-a.out" &
move_a=$!
wait_step "$org_a" 180 cleanup_pending "done"
# Exit 1 only when another node's mover claimed the move first and carried it through.
if wait "$move_a"; then
  expect_in "move of A" "step: cleanup_pending" "$(cat "$events_work/move-a.out")"
else
  grep -qF "held by another node" "$events_work/cli.log" ||
    events_fail "move of A failed: $(cat "$events_work/move-a.out")"
fi
status=$(rustdrive admin tenant move-status --org "$org_a")
expect_in "move-status of A" "$org_a: s0 -> s1" "$status"
expect_in "move-status of A" "verification: " "$status"
expect_in "move-status of A" "source rows kept until: " "$status"
shown=$(rustdrive admin tenant show --org "$org_a")
grep -Eq '^shard +s1$' <<< "$shown" || events_fail "tenant show: $shown"
[ "$(placement "$org_a")" = "s1 2 active" ] || events_fail "A placed $(placement "$org_a")"
[ "$(residency "$s1_url" "$tenant_a")" = "active 2" ] || events_fail "A on s1: $(residency "$s1_url" "$tenant_a")"
[ "$(residency "$s0_url" "$tenant_a")" = "departed 1" ] || events_fail "A on s0: $(residency "$s0_url" "$tenant_a")"
[ "$(pending_outbox "$s1_url" "$tenant_a")" = "$outbox_a" ] ||
  events_fail "A's pending outbox on s1: $(pending_outbox "$s1_url" "$tenant_a")"

echo "=== A's files on s1"
names=(a1.bin a2.txt a3.bin)
for i in 0 1 2; do expect_download "$token_a" "${files_a[$i]}" "$events_work/${names[$i]}"; done
printf 'written on s1\n' > "$events_work/a4.txt"
after=$(upload "$token_a" "$root_a" a4.txt "$events_work/a4.txt")
expect_download "$token_a" "$after" "$events_work/a4.txt"
on_s1=$(sql "$s1_url" "SELECT count(*) FROM nodes WHERE tenant_id = '$tenant_a' AND id = '$after'")
[ "$on_s1" = 1 ] || events_fail "the file written after the move is not on s1"
events_wait 30 "the delivery of $after from s1" delivered "$after"
# Each event once: no webhook-id, and no file's creation, delivered twice across the move.
curl -fsS "$receiver/deliveries" | jq -e '.verified
  | (map(.webhookId) | length == (unique | length))
    and (map(select(.type == "file.created") | .fileId) | length == (unique | length))' \
  > /dev/null || events_fail "a delivery repeated: $(curl -fsS "$receiver/deliveries")"

echo "=== organization B on s0: its move stays in draining, then is aborted"
root_b=$(events_personal_root "$token_b" "$api")
printf 'notes of B\n' > "$events_work/b1.txt"
file_b=$(upload "$token_b" "$root_b" b1.txt "$events_work/b1.txt")
tenant_b=$(tenant_of "$org_b")
# Without a worker nothing dispatches B's events: the drain waits for them.
kill "$worker_pid"
wait "$worker_pid" 2> /dev/null || true
curl -fsS -o /dev/null -H "Authorization: Bearer $token_b" -H 'Content-Type: application/json' \
  -d "{\"targetUrl\": \"$receiver/b\", \"filter\": {\"kinds\": [\"file.created\"]}}" \
  "$api/v1/webhooks"
printf 'undispatched\n' > "$events_work/b2.txt"
upload "$token_b" "$root_b" b2.txt "$events_work/b2.txt" > /dev/null
RUSTDRIVE_MOVE__DRAIN_TIMEOUT_SECONDS=600 rustdrive admin tenant move --org "$org_b" --to s1 \
  > "$events_work/move-b.out" &
move_b=$!
wait_step "$org_b" 60 draining
[ "$(residency "$s0_url" "$tenant_b")" = "fenced 1" ] || events_fail "B on s0: $(residency "$s0_url" "$tenant_b")"
# What holds the drain: B's events the stopped dispatcher has not passed.
undispatched=$(sql "$s0_url" "SELECT count(*) FROM events e
  WHERE e.tenant_id = '$tenant_b' AND NOT e.moved_in
    AND e.seq > coalesce((SELECT after_seq FROM webhook_dispatch_state WHERE singleton), -1)")
[ "$undispatched" -gt 0 ] || events_fail "nothing holds B's drain"
sleep 3
[ "$(move_step "$org_b")" = draining ] || events_fail "B's move left draining: $(move_step "$org_b")"
expect_download "$token_b" "$file_b" "$events_work/b1.txt"
refused=$(curl -sS -D "$events_work/refused.headers" -o "$events_work/refused.json" -w '%{http_code}' \
  -H "Authorization: Bearer $token_b" -H 'Content-Type: text/plain' --data-binary 'fenced' \
  "$api/v1/files?uploadType=media&parentId=$root_b&name=fenced.txt")
expect_moving "a fenced upload" "$refused" "$events_work/refused.headers" "$events_work/refused.json"
refused=$(curl -sS -D "$events_work/folder.headers" -o "$events_work/folder.json" -w '%{http_code}' \
  -H "Authorization: Bearer $token_b" -H 'Content-Type: application/json' \
  -d "{\"name\": \"fenced\", \"parentId\": \"$root_b\", \"kind\": \"folder\"}" "$api/v1/files")
expect_moving "a fenced folder creation" "$refused" "$events_work/folder.headers" "$events_work/folder.json"

# The move command holds the move: the abort is recorded (exit 1), unless that command carried
# it out before move-abort read the move back.
if aborted=$(rustdrive admin tenant move-abort --org "$org_b"); then
  expect_in "move-abort" "step: aborted" "$aborted"
else
  expect_in "move-abort" "abort requested" "$aborted"
fi
if wait "$move_b"; then
  events_fail "the aborted move exited 0: $(cat "$events_work/move-b.out")"
fi
expect_in "move of B" "step: aborted" "$(cat "$events_work/move-b.out")"
grep -qF "the tenant stays on s0" "$events_work/cli.log" || events_fail "the move command named no source"
status=$(rustdrive admin tenant move-status --org "$org_b")
expect_in "move-status of B" "step: aborted" "$status"
expect_in "move-status of B" "error: " "$status"
[ "$(placement "$org_b")" = "s0 1 active" ] || events_fail "B placed $(placement "$org_b")"
[ "$(residency "$s0_url" "$tenant_b")" = "active 1" ] || events_fail "B on s0: $(residency "$s0_url" "$tenant_b")"
[ "$(residency "$s1_url" "$tenant_b")" = "departed 2" ] || events_fail "B on s1: $(residency "$s1_url" "$tenant_b")"
left=$(tenant_rows "$s1_url" "$tenant_b")
[ -z "$left" ] || events_fail "s1 kept rows of B: $left"
expect_download "$token_b" "$file_b" "$events_work/b1.txt"
printf 'after the abort\n' > "$events_work/b3.txt"
again=$(upload "$token_b" "$root_b" b3.txt "$events_work/b3.txt")
expect_download "$token_b" "$again" "$events_work/b3.txt"
# A is untouched by B's move.
expect_download "$token_a" "$after" "$events_work/a4.txt"
echo "tenant move CLI passed"
