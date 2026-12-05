#!/usr/bin/env bash
# Metadata smoke test (task 1.7): runs the example of docs/api/metadata.md against a running
# server and checks that it prints the documented output (write, patch with If-Match, stale
# ETag, hook namespace, size limit, change feed, delete). Then checks a few error answers.
#
#   RUSTDRIVE_URL=http://127.0.0.1:8080 RUSTDRIVE_TOKEN=<access token> scripts/smoke/metadata.sh
#
# The token needs the rustdrive:read and rustdrive:write scopes and a personal drive (any
# non-guest user). Needs bash, curl, jq, head and tr.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=scripts/smoke/lib.sh
. "$here/lib.sh"
: "${RUSTDRIVE_TOKEN:?set RUSTDRIVE_TOKEN to an access token}"
export RUSTDRIVE_URL="${RUSTDRIVE_URL:-http://127.0.0.1:8080}" RUSTDRIVE_TOKEN

smoke_run_example "$here/../../docs/api/metadata.md" metadata

api=$RUSTDRIVE_URL
auth="Authorization: Bearer $RUSTDRIVE_TOKEN"
json="Content-Type: application/json"
root=$(curl -fsS -H "$auth" "$api/v1/drives" | jq -r '.drives[] | select(.kind == "personal") | .rootId')
docs="$api/v1/files/$root/metadata"

smoke_status 401 "$docs/legal.contract"
smoke_status 400 -H "$auth" "$docs/legal.contract.v2"
smoke_status 404 -H "$auth" "$docs/system.labels"
smoke_status 403 -X PUT -H "$auth" -H "$json" -d '{}' "$docs/system.labels"
smoke_status 400 -X PUT -H "$auth" -H "$json" -d '[1]' "$docs/smoke.check"
smoke_status 412 -X PUT -H "$auth" -H "$json" -H 'If-Match: *' -d '{}' "$docs/smoke.check"
smoke_status 404 -H "$auth" "$api/v1/files/00000000-0000-7000-8000-000000000000/metadata/smoke.check"

echo "metadata smoke test passed"
