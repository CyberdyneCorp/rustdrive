#!/usr/bin/env bash
# Starts a real server and runs every smoke script against it: the CI `smoke` job, and the same
# locally. No Pyloros is needed: the `test_issuer` example serves a discovery document and a
# JWKS with a key generated at start, and writes a member token and an admin token of the same
# organization signed with it. The server verifies them like any other; nothing in the product
# is bypassed.
#
#   cargo build -p rustdrive --bin rustdrive --example test_issuer
#   SMOKE_DATABASE_URL=postgres://rustdrive:rustdrive@127.0.0.1:5432/rustdrive \
#   SMOKE_S3_ENDPOINT=http://127.0.0.1:9000 scripts/smoke/run.sh
#
# SMOKE_DATABASE_URL: an empty or already migrated database (the script migrates it).
# SMOKE_S3_ENDPOINT: an S3 store with access key `rustdrive` and secret `rustdrive-dev-secret`;
#   the bucket `rustdrive-smoke` is created when missing.
# Optional: SMOKE_BIN_DIR (default target/debug), SMOKE_API_PORT (18080), SMOKE_ISSUER_PORT
#   (18090), SMOKE_METRICS_PORT (18464), SMOKE_OTLP_PORT (18318).
# The server exports every span to a local collector (scripts/scan_telemetry.py) and logs at
# `debug`; at the end both are scanned for the suite's tokens, keys, passwords and file content,
# and for every link token, file-request token, S3 secret and app password the server handed
# out (recorded by recording-curl.sh) (phase 7, task 3.3).
# Needs bash, curl (7.75+ for --aws-sigv4), openssl, jq, base64, dd, cmp and python3.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
: "${SMOKE_DATABASE_URL:?set SMOKE_DATABASE_URL}" "${SMOKE_S3_ENDPOINT:?set SMOKE_S3_ENDPOINT}"
bin_dir=${SMOKE_BIN_DIR:-$here/../../target/debug}
api_port=${SMOKE_API_PORT:-18080}
issuer_port=${SMOKE_ISSUER_PORT:-18090}
metrics_port=${SMOKE_METRICS_PORT:-18464}
otlp_port=${SMOKE_OTLP_PORT:-18318}
bucket=rustdrive-smoke
work=$(mktemp -d)
pids=()

cleanup() {
  local status=$?
  if [ "$status" -ne 0 ] && [ -f "$work/server.log" ]; then
    echo "--- server log (last 100 lines) ---" >&2
    tail -n 100 "$work/server.log" >&2
  fi
  for pid in "${pids[@]}"; do kill "$pid" 2>/dev/null && wait "$pid" 2>/dev/null || true; done
  rm -rf "$work"
  exit "$status"
}
trap cleanup EXIT

# wait_for SECONDS DESCRIPTION COMMAND...: retries COMMAND every half second.
wait_for() {
  local tries=$(($1 * 2)) what=$2
  shift 2
  until "$@"; do
    tries=$((tries - 1))
    if [ "$tries" -le 0 ]; then
      echo "timed out waiting for $what" >&2
      return 1
    fi
    sleep 0.5
  done
}

# The bucket: 200 when created, 409 when it already exists.
status=$(curl -sS -o /dev/null -w '%{http_code}' -X PUT --aws-sigv4 "aws:amz:us-east-1:s3" \
  -u rustdrive:rustdrive-dev-secret "$SMOKE_S3_ENDPOINT/$bucket")
case $status in
  200 | 409) ;;
  *) echo "creating bucket $bucket answered $status" >&2; exit 1 ;;
esac

# A fresh organization per run, so its tenant and personal drive start empty. The issuer writes
# a member token and an admin token of the same organization.
"$bin_dir/examples/test_issuer" "127.0.0.1:$issuer_port" "$work/token" "smoke-$(date +%s)-$$" \
  "$work/admin-token" &
pids+=($!)
wait_for 30 "the test issuer" test -s "$work/token"

openssl rand -hex 32 > "$work/master.key"
chmod 600 "$work/master.key"
export RUSTDRIVE_DATABASE__URL=$SMOKE_DATABASE_URL
export RUSTDRIVE_BLOB__ENDPOINT=$SMOKE_S3_ENDPOINT RUSTDRIVE_BLOB__ALLOW_HTTP=true
export RUSTDRIVE_BLOB__BUCKET=$bucket RUSTDRIVE_BLOB__ACCESS_KEY_ID=rustdrive
export RUSTDRIVE_BLOB__SECRET_ACCESS_KEY=rustdrive-dev-secret
export RUSTDRIVE_IDENTITY__ISSUER="http://127.0.0.1:$issuer_port"
# Must match tests/support/issuer.rs (AUDIENCE, ROLES_CLIENT).
export RUSTDRIVE_IDENTITY__AUDIENCE=rustdrive-api RUSTDRIVE_IDENTITY__ROLES_CLIENT_ID=rustdrive-test
export RUSTDRIVE_KMS__LOCAL_KEY_FILE=$work/master.key
RUSTDRIVE_API__SIGNING_KEY=$(openssl rand -hex 32)
export RUSTDRIVE_API__SIGNING_KEY
export RUSTDRIVE_API__LISTEN="127.0.0.1:$api_port"
export RUSTDRIVE_OBSERVABILITY__METRICS_ADDR="127.0.0.1:$metrics_port"
# No clamd here: the fake scanner flags only the EICAR test string, which is all
# requests.sh sends it.
export RUSTDRIVE_VIRUS_SCAN__BACKEND=fake RUSTDRIVE_VIRUS_SCAN__ALLOW_FAKE=true
# Every span to the local collector, debug logs, and no readiness grace at the final stop.
python3 "$here/../scan_telemetry.py" receive --port "$otlp_port" --out "$work/spans" &
pids+=($!)
export RUSTDRIVE_OBSERVABILITY__OTLP_ENDPOINT="http://127.0.0.1:$otlp_port"
export RUSTDRIVE_OBSERVABILITY__TRACE_SAMPLE_RATIO=1 RUSTDRIVE_LOG__LEVEL=debug
export RUSTDRIVE_SHUTDOWN__READINESS_GRACE_SECONDS=0

"$bin_dir/rustdrive" migrate 2> "$work/migrate.log" || { cat "$work/migrate.log" >&2; exit 1; }
"$bin_dir/rustdrive" serve --role api,worker 2> "$work/server.log" &
server=$!
pids+=("$server")
export RUSTDRIVE_URL="http://127.0.0.1:$api_port"
wait_for 60 "the server to be ready" curl -fs -m 2 -o /dev/null "$RUSTDRIVE_URL/readyz"

RUSTDRIVE_TOKEN=$(cat "$work/token")
RUSTDRIVE_ADMIN_TOKEN=$(cat "$work/admin-token")
export RUSTDRIVE_TOKEN RUSTDRIVE_ADMIN_TOKEN
# Every credential the server hands out (link and file-request tokens, S3 secrets, app
# passwords) is recorded on the way, for the telemetry scan below.
mkdir "$work/bin"
ln -s "$here/recording-curl.sh" "$work/bin/curl"
SMOKE_REAL_CURL=$(command -v curl)
export SMOKE_REAL_CURL SMOKE_NEEDLES=$work/needles PATH="$work/bin:$PATH"
: > "$SMOKE_NEEDLES"
"$here/files.sh"
"$here/changes.sh"
"$here/links.sh"
"$here/requests.sh"
"$here/metadata.sh"
"$here/metadata-schemas.sh"
"$here/labels.sh"
"$here/annotations.sh"
"$here/comments.sh"
"$here/search.sh"
"$here/access-keys.sh"

# The server exports its last spans as it stops; then nothing it logged or traced may hold a
# token, a key, a password or a fixture's content. The scan fails when no span arrived.
kill -TERM "$server" && wait "$server" || true
[ -s "$SMOKE_NEEDLES" ] || { echo "no credential was recorded for the telemetry scan" >&2; exit 1; }
python3 "$here/../scan_telemetry.py" scan --needles-file "$SMOKE_NEEDLES" \
  --needle "$RUSTDRIVE_TOKEN" --needle "$RUSTDRIVE_ADMIN_TOKEN" \
  --needle "$RUSTDRIVE_API__SIGNING_KEY" --needle "$(cat "$work/master.key")" \
  --needle rustdrive-dev-secret --needle 'twelve bytes' --needle 'hello through a link' \
  --needle 'open sesame' "$work/server.log" "$work/spans"
echo "all smoke tests passed"
