#!/usr/bin/env bash
# Change-feed smoke test (task 9.4): runs the resume example of docs/api/changes.md against a
# running server and checks that it prints the documented output (the five changes in commit
# order). Then checks that a tampered cursor answers 400.
#
#   RUSTDRIVE_URL=http://127.0.0.1:8080 RUSTDRIVE_TOKEN=<access token> scripts/smoke/changes.sh
#
# The token needs the rustdrive:read and rustdrive:write scopes and the drive.create_shared
# permission (any member). Needs bash, curl and jq.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=scripts/smoke/lib.sh
. "$here/lib.sh"
: "${RUSTDRIVE_TOKEN:?set RUSTDRIVE_TOKEN to an access token}"
export RUSTDRIVE_URL="${RUSTDRIVE_URL:-http://127.0.0.1:8080}" RUSTDRIVE_TOKEN

smoke_run_example "$here/../../docs/api/changes.md" resume

auth="Authorization: Bearer $RUSTDRIVE_TOKEN"
cursor=$(curl -fsS -H "$auth" "$RUSTDRIVE_URL/v1/changes/start-cursor" | jq -r .cursor)
smoke_status 400 -H "$auth" "$RUSTDRIVE_URL/v1/changes?cursor=${cursor}00"

echo "changes smoke test passed"
