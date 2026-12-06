#!/usr/bin/env bash
# The phase-5 end-to-end gate (task 7.1): `serve --role hooks` as its own process, holding only
# the hooks settings, and one `api,worker,s3,dav` node calling it. With the `reject_executables`
# example bound as a pre-commit hook, an executable is rejected with the hook's reason through
# REST, S3 PutObject (aws-cli) and WebDAV PUT (curl), and a text file passes through each. Then
# a webhook delivers a signed `file.created` to a local receiver that checks it with the
# documented receiver example (docs/api/webhooks.md; the egress development overrides are on for
# this node only, as decision C5 allows for local receivers).
#
#   cargo build -p rustdrive --bin rustdrive --example test_issuer
#   scripts/build_hooks.sh build/hooks
#   EVENTS_DATABASE_URL=postgres://rustdrive:rustdrive@127.0.0.1:5432/rustdrive \
#   EVENTS_BLOB_ENDPOINT=http://127.0.0.1:9000 \
#   EVENTS_HOOK_COMPONENT=build/hooks/reject-executables.wasm tests/events/gate.sh
#
# AWS names aws-cli (default `aws`). Needs psql besides lib.sh's tools. Ports: api 18321, s3
# 18322, dav 18323, hooks 18324, receiver 18325, metrics 18331 and 18332.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=tests/events/lib.sh
. "$here/lib.sh"
: "${EVENTS_HOOK_COMPONENT:?set EVENTS_HOOK_COMPONENT to reject-executables.wasm}"
aws_bin=${AWS:-aws}
command -v "$aws_bin" > /dev/null || events_fail "aws-cli not found: set AWS"
command -v psql > /dev/null || events_fail "psql not found"
api="http://127.0.0.1:18321"
s3="http://127.0.0.1:18322"
dav="http://127.0.0.1:18323"
hooks_addr="127.0.0.1:18324"
receiver="http://127.0.0.1:18325"
reason="ELF executables are not allowed"

events_setup
hooks_token=$(openssl rand -hex 32)

# The hooks role with nothing but its own settings: no database, blob store, KMS or identity.
env -i PATH="$PATH" HOME="$HOME" RUSTDRIVE_HOOKS__LISTEN="$hooks_addr" \
  RUSTDRIVE_HOOKS__TOKEN="$hooks_token" RUSTDRIVE_OBSERVABILITY__METRICS_ADDR=127.0.0.1:18332 \
  "$events_server" serve --role hooks 2> "$events_work/events-hooks.log" &
events_pids+=($!)
events_wait 30 "the hooks role" bash -c "exec 2> /dev/null 3<> /dev/tcp/${hooks_addr/://}"

python3 -I "$here/receiver.py" 18325 2> "$events_work/receiver.log" &
events_pids+=($!)
events_wait 30 "the receiver" curl -fs -m 2 -o /dev/null "$receiver/deliveries"

events_serve events-gate api,worker,s3,dav 18321 18331 \
  RUSTDRIVE_S3__LISTEN=127.0.0.1:18322 RUSTDRIVE_DAV__LISTEN=127.0.0.1:18323 \
  RUSTDRIVE_DAV__ALLOW_INSECURE_HTTP=true \
  RUSTDRIVE_HOOKS__ENDPOINT="$hooks_addr" RUSTDRIVE_HOOKS__TOKEN="$hooks_token" \
  RUSTDRIVE_EGRESS__ALLOW_HTTP=true RUSTDRIVE_EGRESS__ALLOW_PRIVATE_TARGETS=true \
  RUSTDRIVE_WEBHOOKS__DISPATCH_INTERVAL_MS=200
events_wait 30 "the s3 listener" curl -s -m 2 -o /dev/null "$s3/"
events_wait 30 "the dav listener" curl -s -m 2 -o /dev/null "$dav/dav/"

admin=(-H "Authorization: Bearer $RUSTDRIVE_ADMIN_TOKEN")
member=(-H "Authorization: Bearer $RUSTDRIVE_TOKEN")
printf '\177ELF\002\001\001\000gate executable\n' > "$events_work/tool.bin"
printf 'plain text\n' > "$events_work/notes.txt"

# expect_json WHAT JQ_FILTER JSON: the filter holds (jq -e) on the JSON.
expect_json() {
  jq -e "$2" <<< "$3" > /dev/null || events_fail "$1: $3"
}

echo "=== hook: upload, test, bind"
component=$(curl -fsS "${admin[@]}" -H 'Content-Type: application/wasm' \
  --data-binary "@$EVENTS_HOOK_COMPONENT" "$api/v1/hooks?name=reject_executables")
component_id=$(jq -r .id <<< "$component")
tested=$(curl -fsS "${admin[@]}" --data-binary "@$events_work/tool.bin" \
  "$api/v1/hooks/$component_id/test?name=tool.bin&mimeType=application/octet-stream")
expect_json "the test run rejects the executable" \
  ".preCommit.outcome == \"rejected\" and .preCommit.reason == \"$reason\"" "$tested"
binding=$(curl -fsS "${admin[@]}" -H 'Content-Type: application/json' \
  -d "{\"componentId\": \"$component_id\", \"trigger\": \"pre_commit\", \"enabled\": true}" \
  "$api/v1/hook-bindings")
expect_json "the binding is enabled" '.enabled == true' "$binding"

echo "=== REST"
root=$(events_personal_root "$RUSTDRIVE_TOKEN" "$api")
upload() {
  curl -sS -o "$events_work/answer.json" -w '%{http_code}' "${member[@]}" \
    -H 'Content-Type: application/octet-stream' --data-binary "@$1" \
    "$api/v1/files?uploadType=media&parentId=$root&name=$2"
}
status=$(upload "$events_work/tool.bin" rest-tool.bin)
[ "$status" = 422 ] || events_fail "REST executable upload answered $status"
expect_json "REST rejection" ".code == \"hook_rejected\" and .reason == \"$reason\"" \
  "$(cat "$events_work/answer.json")"
status=$(upload "$events_work/notes.txt" rest-notes.txt)
[ "$status" = 201 ] || events_fail "REST text upload answered $status: $(cat "$events_work/answer.json")"

echo "=== S3 PutObject (aws-cli)"
read -r key_id key_secret < <(curl -fsS "${member[@]}" -H 'Content-Type: application/json' \
  -d '{"kind": "s3", "label": "events gate"}' "$api/v1/access-keys" | jq -r '"\(.key.id) \(.secret)"')
export AWS_ACCESS_KEY_ID=$key_id AWS_SECRET_ACCESS_KEY=$key_secret AWS_DEFAULT_REGION=us-east-1
export AWS_SHARED_CREDENTIALS_FILE=/dev/null AWS_CONFIG_FILE=/dev/null
s3_cli() { command "$aws_bin" --endpoint-url "$s3" "$@"; }
if s3_cli s3api put-object --bucket personal --key s3-tool.bin --body "$events_work/tool.bin" \
  > /dev/null 2> "$events_work/aws.err"; then
  events_fail "S3 PutObject of an executable succeeded"
fi
grep -q "(AccessDenied).*$reason" "$events_work/aws.err" ||
  events_fail "S3 rejection: $(cat "$events_work/aws.err")"
s3_cli s3api put-object --bucket personal --key s3-notes.txt --body "$events_work/notes.txt" > /dev/null

echo "=== WebDAV PUT"
read -r dav_user dav_password < <(curl -fsS "${member[@]}" -H 'Content-Type: application/json' \
  -d '{"kind": "webdav", "label": "events gate"}' "$api/v1/access-keys" | jq -r '"\(.key.id) \(.secret)"')
dav_put() {
  curl -sS -o "$events_work/answer.txt" -w '%{http_code}' -u "$dav_user:$dav_password" \
    -T "$1" "$dav/dav/personal/$2"
}
status=$(dav_put "$events_work/tool.bin" dav-tool.bin)
[ "$status" = 403 ] || events_fail "WebDAV executable PUT answered $status"
grep -qx "$reason" "$events_work/answer.txt" ||
  events_fail "WebDAV rejection: $(cat "$events_work/answer.txt")"
status=$(dav_put "$events_work/notes.txt" dav-notes.txt)
[ "$status" = 201 ] || events_fail "WebDAV text PUT answered $status"

echo "=== what was stored and run"
# shellcheck disable=SC2016 # a JMESPath literal, not a shell expansion
keys=$(s3_cli s3api list-objects-v2 --bucket personal --query 'Contents[].Key' --output text | tr '\t' '\n' | sort)
[ "$keys" = "$(printf 'dav-notes.txt\nrest-notes.txt\ns3-notes.txt')" ] ||
  events_fail "the drive holds: $keys"
runs=$(curl -fsS "${admin[@]}" "$api/v1/hooks/$component_id/runs")
expect_json "three rejected and three accepted pre-commit runs" \
  '[.runs[] | select(.trigger == "pre_commit") | .outcome] | (map(select(. == "rejected")) | length) == 3
   and (map(select(. == "accepted")) | length) == 3' "$runs"
# A change stream makes sure the node's one listener is open, then exactly one must exist.
curl -sN -m 60 "${member[@]}" "$api/v1/changes/watch" > "$events_work/stream.txt" 2> /dev/null &
events_pids+=($!)
events_wait 30 "the change stream" grep -q '^retry:' "$events_work/stream.txt"
listeners=$(psql "$EVENTS_DATABASE_URL" -XAtq -c "SELECT count(*) FROM pg_stat_activity
  WHERE application_name = 'events-gate' AND query ILIKE 'LISTEN%'")
[ "$listeners" = 1 ] || events_fail "the node holds $listeners LISTEN backends, expected 1"

echo "=== webhook delivery to the documented receiver"
created=$(curl -fsS "${admin[@]}" -H 'Content-Type: application/json' \
  -d "{\"targetUrl\": \"$receiver/rustdrive\", \"filter\": {\"kinds\": [\"file.created\"]}}" \
  "$api/v1/webhooks")
webhook_id=$(jq -r .id <<< "$created")
jq -r .secret <<< "$created" | curl -fsS -X PUT --data-binary @- "$receiver/secret"
admin_root=$(events_personal_root "$RUSTDRIVE_ADMIN_TOKEN" "$api")
file_id=$(curl -fsS "${admin[@]}" -H 'Content-Type: text/plain' --data-binary 'for the receiver' \
  "$api/v1/files?uploadType=media&parentId=$admin_root&name=webhook.txt" | jq -r .id)
delivered() {
  curl -fsS "$receiver/deliveries" |
    jq -e --arg f "$file_id" '.verified | any(.type == "file.created" and .fileId == $f)' > /dev/null
}
events_wait 30 "the verified delivery of $file_id" delivered
expect_json "the receiver refused nothing" '.refused == 0' "$(curl -fsS "$receiver/deliveries")"
logged() {
  curl -fsS "${admin[@]}" "$api/v1/webhooks/$webhook_id/deliveries" |
    jq -e --arg f "$file_id" '.deliveries | any(.fileId == $f and .status == "succeeded")' > /dev/null
}
events_wait 10 "the delivery log entry" logged
echo "events gate passed"
