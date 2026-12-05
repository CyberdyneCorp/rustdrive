#!/usr/bin/env bash
# Labels smoke test (task 3.4): runs the example of docs/api/labels.md against a running server
# and checks that it prints the documented output (create, duplicate, attach, change feed,
# admin recolor and delete). Then checks that an unknown label answers 404 and a malformed ID
# 400, and that a member cannot delete a label.
#
#   RUSTDRIVE_URL=http://127.0.0.1:8080 RUSTDRIVE_TOKEN=<member token> \
#   RUSTDRIVE_ADMIN_TOKEN=<admin token> scripts/smoke/labels.sh
#
# RUSTDRIVE_TOKEN needs the rustdrive:read and rustdrive:write scopes and the member (or admin)
# role; RUSTDRIVE_ADMIN_TOKEN the admin role and the rustdrive:admin scope, in the same
# organization. Needs bash, curl, jq and tr.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=scripts/smoke/lib.sh
. "$here/lib.sh"
: "${RUSTDRIVE_TOKEN:?set RUSTDRIVE_TOKEN to a member access token}"
: "${RUSTDRIVE_ADMIN_TOKEN:?set RUSTDRIVE_ADMIN_TOKEN to an admin access token}"
export RUSTDRIVE_URL="${RUSTDRIVE_URL:-http://127.0.0.1:8080}" RUSTDRIVE_TOKEN RUSTDRIVE_ADMIN_TOKEN

smoke_run_example "$here/../../docs/api/labels.md" labels

auth="Authorization: Bearer $RUSTDRIVE_TOKEN"
admin="Authorization: Bearer $RUSTDRIVE_ADMIN_TOKEN"
unknown=00000000-0000-0000-0000-00000000beef
smoke_status 404 -X DELETE -H "$admin" "$RUSTDRIVE_URL/v1/labels/$unknown"
smoke_status 400 -X DELETE -H "$admin" "$RUSTDRIVE_URL/v1/labels/not-a-uuid"
id=$(curl -fsS -H "$auth" -H "Content-Type: application/json" "$RUSTDRIVE_URL/v1/labels" \
  -d "{\"name\":\"smoke-$$\",\"color\":\"#000000\"}" | jq -r .id)
smoke_status 403 -X DELETE -H "$auth" "$RUSTDRIVE_URL/v1/labels/$id"
smoke_status 204 -X DELETE -H "$admin" "$RUSTDRIVE_URL/v1/labels/$id"

echo "labels smoke test passed"
