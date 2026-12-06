# shellcheck shell=bash
# Shared by the phase-5 exit gate scripts (two-nodes.sh, gate.sh): serves rustdrive processes on
# the runner against Postgres and an S3 store, as tests/s3/serve.sh does. Sourced, not run. No
# Pyloros is needed: the `test_issuer` example signs a member token and an admin token of a fresh
# organization and answers the role read in place of Pyloros. Nothing in the product is bypassed.
#
#   cargo build -p rustdrive --bin rustdrive --example test_issuer
#
# EVENTS_DATABASE_URL: an empty or already migrated database (it is migrated).
# EVENTS_BLOB_ENDPOINT: an S3 store with access key `rustdrive` and secret
#   `rustdrive-dev-secret`; the bucket `rustdrive-events` is created when missing.
# Optional: EVENTS_BIN_DIR (default target/debug) and EVENTS_SERVER_BIN (the server binary,
#   default $EVENTS_BIN_DIR/rustdrive; a copy under another name keeps a broad `pkill rustdrive`
#   on a shared machine from stopping the run), EVENTS_ISSUER_PORT (18390).
#
# After events_setup: RUSTDRIVE_TOKEN (member) and RUSTDRIVE_ADMIN_TOKEN (admin) are exported,
# with the configuration every node shares. Everything started stops and the work directory goes
# when the shell exits. Needs bash, curl (7.75+), jq, openssl and python3.

events_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
events_work=$(mktemp -d)
events_pids=()
events_bin_dir=${EVENTS_BIN_DIR:-$events_root/target/debug}
events_server=${EVENTS_SERVER_BIN:-$events_bin_dir/rustdrive}

events_cleanup() {
  local status=$? log
  if [ "$status" -ne 0 ]; then
    for log in "$events_work"/*.log; do
      [ -f "$log" ] || continue
      echo "--- $(basename "$log") (last 60 lines) ---" >&2
      tail -n 60 "$log" >&2
    done
  fi
  for pid in "${events_pids[@]}"; do kill "$pid" 2>/dev/null && wait "$pid" 2>/dev/null || true; done
  rm -rf "$events_work"
  exit "$status"
}
trap events_cleanup EXIT

# events_wait SECONDS DESCRIPTION COMMAND...: retries COMMAND every half second.
events_wait() {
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

events_fail() {
  echo "FAIL: $*" >&2
  exit 1
}

events_uuid() {
  python3 -c 'import uuid; print(uuid.uuid4())'
}

# events_setup: the bucket, the test issuer, the shared configuration and the migration.
events_setup() {
  : "${EVENTS_DATABASE_URL:?set EVENTS_DATABASE_URL}" "${EVENTS_BLOB_ENDPOINT:?set EVENTS_BLOB_ENDPOINT}"
  local issuer_port=${EVENTS_ISSUER_PORT:-18390} status
  status=$(curl -sS -o /dev/null -w '%{http_code}' -X PUT --aws-sigv4 "aws:amz:us-east-1:s3" \
    -u rustdrive:rustdrive-dev-secret "$EVENTS_BLOB_ENDPOINT/rustdrive-events")
  case $status in
    200 | 409) ;;
    *) events_fail "creating blob bucket rustdrive-events answered $status" ;;
  esac

  # UUID subjects: Rustdrive's role lookup asks the role read only about those.
  TEST_ISSUER_MEMBER=$(events_uuid) TEST_ISSUER_ADMIN=$(events_uuid) \
    "$events_bin_dir/examples/test_issuer" "127.0.0.1:$issuer_port" "$events_work/token" \
    "events-$(date +%s)-$$" "$events_work/admin-token" &
  events_pids+=($!)
  events_wait 30 "the test issuer" test -s "$events_work/admin-token"

  openssl rand -hex 32 > "$events_work/master.key"
  chmod 600 "$events_work/master.key"
  export RUSTDRIVE_DATABASE__URL=$EVENTS_DATABASE_URL RUSTDRIVE_DATABASE__MAX_CONNECTIONS=30
  export RUSTDRIVE_BLOB__ENDPOINT=$EVENTS_BLOB_ENDPOINT RUSTDRIVE_BLOB__ALLOW_HTTP=true
  export RUSTDRIVE_BLOB__BUCKET=rustdrive-events RUSTDRIVE_BLOB__ACCESS_KEY_ID=rustdrive
  export RUSTDRIVE_BLOB__SECRET_ACCESS_KEY=rustdrive-dev-secret
  export RUSTDRIVE_IDENTITY__ISSUER="http://127.0.0.1:$issuer_port"
  # Must match crates/bin/rustdrive/tests/support/issuer.rs (AUDIENCE, ROLES_CLIENT).
  export RUSTDRIVE_IDENTITY__AUDIENCE=rustdrive-api RUSTDRIVE_IDENTITY__ROLES_CLIENT_ID=rustdrive-test
  # The issuer answers the role read (webhook deliveries, access keys) for any service client.
  export RUSTDRIVE_AUTHZ__PYLOROS__URL="http://127.0.0.1:$issuer_port"
  export RUSTDRIVE_AUTHZ__PYLOROS__CLIENT_ID=events RUSTDRIVE_AUTHZ__PYLOROS__CLIENT_SECRET=events
  export RUSTDRIVE_KMS__LOCAL_KEY_FILE=$events_work/master.key
  # Every node signs and verifies the same cursors and page tokens.
  RUSTDRIVE_API__SIGNING_KEY=$(openssl rand -hex 32)
  export RUSTDRIVE_API__SIGNING_KEY
  export RUSTDRIVE_VIRUS_SCAN__BACKEND=fake RUSTDRIVE_VIRUS_SCAN__ALLOW_FAKE=true

  "$events_server" migrate 2> "$events_work/migrate.log" || events_fail "migrate failed"
  RUSTDRIVE_TOKEN=$(cat "$events_work/token")
  RUSTDRIVE_ADMIN_TOKEN=$(cat "$events_work/admin-token")
  export RUSTDRIVE_TOKEN RUSTDRIVE_ADMIN_TOKEN
}

# events_url_with_app_name URL NAME: URL with `application_name=NAME`, so the node's backends
# can be told apart in pg_stat_activity.
events_url_with_app_name() {
  case $1 in
    *\?*) echo "$1&application_name=$2" ;;
    *) echo "$1?application_name=$2" ;;
  esac
}

# events_serve NAME ROLES API_PORT METRICS_PORT [VAR=VALUE...]: starts `serve --role ROLES` with
# the shared configuration plus the given variables, its log in $events_work/NAME.log, its
# database backends named NAME, and waits for /readyz.
events_serve() {
  local name=$1 roles=$2 api_port=$3 metrics_port=$4
  shift 4
  env RUSTDRIVE_DATABASE__URL="$(events_url_with_app_name "$EVENTS_DATABASE_URL" "$name")" \
    RUSTDRIVE_API__LISTEN="127.0.0.1:$api_port" \
    RUSTDRIVE_OBSERVABILITY__METRICS_ADDR="127.0.0.1:$metrics_port" "$@" \
    "$events_server" serve --role "$roles" 2> "$events_work/$name.log" &
  events_pids+=($!)
  events_wait 60 "$name to be ready" curl -fs -m 2 -o /dev/null "http://127.0.0.1:$api_port/readyz"
}

# events_personal_root TOKEN API: the root folder of the token's personal drive.
events_personal_root() {
  curl -fsS -H "Authorization: Bearer $1" "$2/v1/drives" |
    jq -r '.drives[] | select(.kind == "personal") | .rootId'
}
