#!/usr/bin/env bash
# Upload and download smoke test (task 7.7): runs the examples of docs/api/files.md against a
# running server and checks they print the documented output, then checks a few error answers.
#
#   RUSTDRIVE_URL=http://127.0.0.1:8080 RUSTDRIVE_TOKEN=<access token> scripts/smoke/files.sh
#
# The token needs the rustdrive:read and rustdrive:write scopes and a personal drive (any
# non-guest user). Needs bash, curl, jq, base64, dd and cmp.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=scripts/smoke/lib.sh
. "$here/lib.sh"
: "${RUSTDRIVE_TOKEN:?set RUSTDRIVE_TOKEN to an access token}"
export RUSTDRIVE_URL="${RUSTDRIVE_URL:-http://127.0.0.1:8080}" RUSTDRIVE_TOKEN

smoke_run_example "$here/../../docs/api/files.md" files

api=$RUSTDRIVE_URL
auth="Authorization: Bearer $RUSTDRIVE_TOKEN"
root=$(curl -fsS -H "$auth" "$api/v1/drives" | jq -r '.drives[] | select(.kind == "personal") | .rootId')
file=$(printf 'twelve bytes' | curl -fsS -H "$auth" --data-binary @- \
  "$api/v1/files?uploadType=media&parentId=$root&name=errors-$$.txt" | jq -r .id)

smoke_status 401 "$api/v1/files/$file/content"
smoke_status 416 -H "$auth" -H "Range: bytes=100-" "$api/v1/files/$file/content"
# The If-Range promise of the doc: a stale validator sends the whole file, not the range.
smoke_status 206 -H "$auth" -H "Range: bytes=5-" "$api/v1/files/$file/content"
smoke_status 200 -H "$auth" -H "Range: bytes=5-" -H 'If-Range: "stale"' "$api/v1/files/$file/content"
smoke_status 409 -H "$auth" -H "Content-Type: text/plain" --data-binary 'again' \
  "$api/v1/files?uploadType=media&parentId=$root&name=errors-$$.txt"

echo "files smoke test passed"
