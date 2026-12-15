# shellcheck shell=bash
# Serves one rustdrive node with the api, worker, s3 and dav roles for the client compatibility
# runs (tests/s3/run.sh and tests/webdav/run.sh). Sourced, not run. No Pyloros is needed: the `test_issuer` example signs a member
# token and an admin token of a fresh organization and stands in for Pyloros' role read, which
# access keys and app passwords need (decision C2 of D-4a.6). Nothing in the product is bypassed.
#
#   cargo build -p rustdrive --bin rustdrive --example test_issuer
#   COMPAT_DATABASE_URL=postgres://rustdrive:rustdrive@127.0.0.1:5432/rustdrive \
#   COMPAT_BLOB_ENDPOINT=http://127.0.0.1:9000 tests/s3/run.sh
#
# COMPAT_DATABASE_URL: an empty or already migrated database (it is migrated).
# COMPAT_BLOB_ENDPOINT: the blob store, an S3 store with access key `rustdrive` and secret
#   `rustdrive-dev-secret`; the bucket `rustdrive-compat` is created when missing.
# Optional: COMPAT_BIN_DIR (default target/debug), COMPAT_SERVER_BIN (the server binary, default
#   $COMPAT_BIN_DIR/rustdrive; a copy under another name keeps a broad `pkill rustdrive` on a
#   shared machine from stopping the run) and the ports COMPAT_API_PORT (18180),
#   COMPAT_S3_PORT (18181), COMPAT_DAV_PORT (18182), COMPAT_ISSUER_PORT (18190),
#   COMPAT_METRICS_PORT (18564).
#
# After compat_serve: RUSTDRIVE_URL, RUSTDRIVE_TOKEN (member), RUSTDRIVE_ADMIN_TOKEN (admin),
# COMPAT_S3_URL and COMPAT_DAV_URL are exported, and compat_credential creates keys. Everything
# stops and the work directory goes when the shell exits. Needs bash, curl (7.75+), jq, openssl
# and python3.

compat_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
compat_work=$(mktemp -d)
compat_pids=()

compat_cleanup() {
  local status=$?
  if [ "$status" -ne 0 ] && [ -f "$compat_work/server.log" ]; then
    echo "--- server log (last 100 lines) ---" >&2
    tail -n 100 "$compat_work/server.log" >&2
  fi
  for pid in "${compat_pids[@]}"; do kill "$pid" 2>/dev/null && wait "$pid" 2>/dev/null || true; done
  rm -rf "$compat_work"
  exit "$status"
}
trap compat_cleanup EXIT

# compat_wait SECONDS DESCRIPTION COMMAND...: retries COMMAND every half second.
compat_wait() {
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

compat_uuid() {
  python3 -c 'import uuid; print(uuid.uuid4())'
}

compat_blob_bucket() {
  local status
  status=$(curl -sS -o /dev/null -w '%{http_code}' -X PUT --aws-sigv4 "aws:amz:us-east-1:s3" \
    -u rustdrive:rustdrive-dev-secret "$COMPAT_BLOB_ENDPOINT/rustdrive-compat")
  case $status in
    200 | 409) ;;
    *) echo "creating blob bucket rustdrive-compat answered $status" >&2; return 1 ;;
  esac
}

compat_serve() {
  : "${COMPAT_DATABASE_URL:?set COMPAT_DATABASE_URL}" "${COMPAT_BLOB_ENDPOINT:?set COMPAT_BLOB_ENDPOINT}"
  local bin_dir=${COMPAT_BIN_DIR:-$compat_root/target/debug}
  local api_port=${COMPAT_API_PORT:-18180} s3_port=${COMPAT_S3_PORT:-18181}
  local dav_port=${COMPAT_DAV_PORT:-18182} issuer_port=${COMPAT_ISSUER_PORT:-18190}
  local metrics_port=${COMPAT_METRICS_PORT:-18564}
  compat_blob_bucket

  # UUID subjects: Rustdrive's role lookup asks Pyloros only about those.
  TEST_ISSUER_MEMBER=$(compat_uuid) TEST_ISSUER_ADMIN=$(compat_uuid) \
    "$bin_dir/examples/test_issuer" "127.0.0.1:$issuer_port" "$compat_work/token" \
    "compat-$(date +%s)-$$" "$compat_work/admin-token" &
  compat_pids+=($!)
  compat_wait 30 "the test issuer" test -s "$compat_work/token"

  openssl rand -hex 32 > "$compat_work/master.key"
  chmod 600 "$compat_work/master.key"
  export RUSTDRIVE_DATABASE__URL=$COMPAT_DATABASE_URL
  # Eight worker singletons and the s3 and dav roles' LISTEN connections stay checked out
  # (docs/operations.md, "Singletons"); the rest serves the suites' parallel requests.
  export RUSTDRIVE_DATABASE__MAX_CONNECTIONS=40
  export RUSTDRIVE_BLOB__ENDPOINT=$COMPAT_BLOB_ENDPOINT RUSTDRIVE_BLOB__ALLOW_HTTP=true
  export RUSTDRIVE_BLOB__BUCKET=rustdrive-compat RUSTDRIVE_BLOB__ACCESS_KEY_ID=rustdrive
  export RUSTDRIVE_BLOB__SECRET_ACCESS_KEY=rustdrive-dev-secret
  export RUSTDRIVE_IDENTITY__ISSUER="http://127.0.0.1:$issuer_port"
  # Must match crates/bin/rustdrive/tests/support/issuer.rs (AUDIENCE, ROLES_CLIENT).
  export RUSTDRIVE_IDENTITY__AUDIENCE=rustdrive-api RUSTDRIVE_IDENTITY__ROLES_CLIENT_ID=rustdrive-test
  # The issuer answers the role read for any service client.
  export RUSTDRIVE_AUTHZ__PYLOROS__URL="http://127.0.0.1:$issuer_port"
  export RUSTDRIVE_AUTHZ__PYLOROS__CLIENT_ID=compat RUSTDRIVE_AUTHZ__PYLOROS__CLIENT_SECRET=compat
  export RUSTDRIVE_KMS__LOCAL_KEY_FILE=$compat_work/master.key
  RUSTDRIVE_API__SIGNING_KEY=$(openssl rand -hex 32)
  export RUSTDRIVE_API__SIGNING_KEY
  export RUSTDRIVE_API__LISTEN="127.0.0.1:$api_port"
  export RUSTDRIVE_S3__LISTEN="127.0.0.1:$s3_port" RUSTDRIVE_DAV__LISTEN="127.0.0.1:$dav_port"
  # Plain HTTP on the loopback, development only (decision C13).
  export RUSTDRIVE_DAV__ALLOW_INSECURE_HTTP=true
  # The suites authenticate thousands of times; failures they provoke on purpose must not
  # lock the keys out.
  export RUSTDRIVE_ACCESS_KEYS__FAILED_AUTH_PER_WINDOW=100000
  export RUSTDRIVE_OBSERVABILITY__METRICS_ADDR="127.0.0.1:$metrics_port"
  export RUSTDRIVE_VIRUS_SCAN__BACKEND=fake RUSTDRIVE_VIRUS_SCAN__ALLOW_FAKE=true

  local server=${COMPAT_SERVER_BIN:-$bin_dir/rustdrive}
  "$server" migrate 2> "$compat_work/migrate.log" ||
    { cat "$compat_work/migrate.log" >&2; return 1; }
  "$server" serve --role api,worker,s3,dav 2> "$compat_work/server.log" &
  compat_pids+=($!)
  export RUSTDRIVE_URL="http://127.0.0.1:$api_port"
  export COMPAT_S3_URL="http://127.0.0.1:$s3_port" COMPAT_DAV_URL="http://127.0.0.1:$dav_port"
  compat_wait 60 "the server to be ready" curl -fs -m 2 -o /dev/null "$RUSTDRIVE_URL/readyz"
  compat_wait 30 "the s3 listener" curl -s -m 2 -o /dev/null "$COMPAT_S3_URL/"
  compat_wait 30 "the dav listener" curl -s -m 2 -o /dev/null "$COMPAT_DAV_URL/dav/"

  RUSTDRIVE_TOKEN=$(cat "$compat_work/token")
  RUSTDRIVE_ADMIN_TOKEN=$(cat "$compat_work/admin-token")
  export RUSTDRIVE_TOKEN RUSTDRIVE_ADMIN_TOKEN
}

# compat_credential TOKEN KIND LABEL: creates an `s3` key or a `webdav` app password for the
# token's user and prints "<key id> <secret>".
compat_credential() {
  curl -fsS -H "Authorization: Bearer $1" -H "Content-Type: application/json" \
    -d "{\"kind\":\"$2\",\"label\":\"$3\"}" "$RUSTDRIVE_URL/v1/access-keys" |
    jq -r '"\(.key.id) \(.secret)"'
}

# compat_subject TOKEN: the token's subject, as Rustdrive sees it (`GET /v1/me`).
compat_subject() {
  curl -fsS -H "Authorization: Bearer $1" "$RUSTDRIVE_URL/v1/me" | jq -er .subject
}

# compat_cap SUBJECT [BYTES]: sets SUBJECT's storage cap to BYTES, or removes it without BYTES,
# as the organization's admin (`PUT`/`DELETE /v1/admin/usage/users/{subject}/cap`; the admin
# token holds `rustdrive:admin`, `rustdrive:write` and the admin role's `drive.admin.quotas`).
compat_cap() {
  local url="$RUSTDRIVE_URL/v1/admin/usage/users/$1/cap"
  if [ $# -ge 2 ]; then
    curl -fsS -o /dev/null -X PUT -H "Authorization: Bearer $RUSTDRIVE_ADMIN_TOKEN" \
      -H "Content-Type: application/json" -d "{\"capBytes\":$2}" "$url"
  else
    curl -fsS -o /dev/null -X DELETE -H "Authorization: Bearer $RUSTDRIVE_ADMIN_TOKEN" "$url"
  fi
}
