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
#   (18090), SMOKE_METRICS_PORT (18464).
# Needs bash, curl (7.75+ for --aws-sigv4), openssl, jq, base64, dd and cmp.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
: "${SMOKE_DATABASE_URL:?set SMOKE_DATABASE_URL}" "${SMOKE_S3_ENDPOINT:?set SMOKE_S3_ENDPOINT}"
bin_dir=${SMOKE_BIN_DIR:-$here/../../target/debug}
api_port=${SMOKE_API_PORT:-18080}
issuer_port=${SMOKE_ISSUER_PORT:-18090}
metrics_port=${SMOKE_METRICS_PORT:-18464}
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

"$bin_dir/rustdrive" migrate 2> "$work/migrate.log" || { cat "$work/migrate.log" >&2; exit 1; }
"$bin_dir/rustdrive" serve --role api,worker 2> "$work/server.log" &
pids+=($!)
export RUSTDRIVE_URL="http://127.0.0.1:$api_port"
wait_for 60 "the server to be ready" curl -fs -m 2 -o /dev/null "$RUSTDRIVE_URL/readyz"

RUSTDRIVE_TOKEN=$(cat "$work/token")
RUSTDRIVE_ADMIN_TOKEN=$(cat "$work/admin-token")
export RUSTDRIVE_TOKEN RUSTDRIVE_ADMIN_TOKEN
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
echo "all smoke tests passed"
