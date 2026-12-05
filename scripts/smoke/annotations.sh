#!/usr/bin/env bash
# Annotation smoke test: runs the example of docs/api/annotations.md against a running server
# and checks that it prints the documented output (create, 422 anchor, survive a new version,
# resolve, reopen with a new body, delete, events without bodies). Then checks that a folder
# takes no annotation (400) and an unknown file answers 404.
#
#   RUSTDRIVE_URL=http://127.0.0.1:8080 RUSTDRIVE_TOKEN=<access token> scripts/smoke/annotations.sh
#
# The token needs the rustdrive:read and rustdrive:write scopes. Needs bash, curl and jq.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=scripts/smoke/lib.sh
. "$here/lib.sh"
: "${RUSTDRIVE_TOKEN:?set RUSTDRIVE_TOKEN to an access token}"
export RUSTDRIVE_URL="${RUSTDRIVE_URL:-http://127.0.0.1:8080}" RUSTDRIVE_TOKEN

smoke_run_example "$here/../../docs/api/annotations.md" annotations

auth="Authorization: Bearer $RUSTDRIVE_TOKEN"
anchor='{"anchor":{"type":"text_range","start":0,"end":1},"body":{}}'
root=$(curl -fsS -H "$auth" "$RUSTDRIVE_URL/v1/drives" \
  | jq -r '.drives[] | select(.kind == "personal") | .rootId')
smoke_status 400 -H "$auth" -H "Content-Type: application/json" -d "$anchor" \
  "$RUSTDRIVE_URL/v1/files/$root/annotations"
smoke_status 404 -H "$auth" "$RUSTDRIVE_URL/v1/files/0190a5e0-0000-7000-8000-000000000001/annotations"

echo "annotations smoke test passed"
