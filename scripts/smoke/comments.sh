#!/usr/bin/env bash
# Comments smoke test: runs the example of docs/api/comments.md against a running server and
# checks that it prints the documented output (thread, replies joining the root, mentions, the
# 422 for a mention of a non-reader, resolve, a deleted root kept for its replies, the change
# feed). Then checks that a folder takes no comments and an unknown comment answers 404.
#
#   RUSTDRIVE_URL=http://127.0.0.1:8080 RUSTDRIVE_TOKEN=<access token> scripts/smoke/comments.sh
#
# The token needs the rustdrive:read and rustdrive:write scopes. Needs bash, curl and jq.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=scripts/smoke/lib.sh
. "$here/lib.sh"
: "${RUSTDRIVE_TOKEN:?set RUSTDRIVE_TOKEN to an access token}"
export RUSTDRIVE_URL="${RUSTDRIVE_URL:-http://127.0.0.1:8080}" RUSTDRIVE_TOKEN

smoke_run_example "$here/../../docs/api/comments.md" comments

auth="Authorization: Bearer $RUSTDRIVE_TOKEN"
root=$(curl -fsS -H "$auth" "$RUSTDRIVE_URL/v1/drives" \
  | jq -r '.drives[] | select(.kind == "personal") | .rootId')
smoke_status 400 -H "$auth" -H "Content-Type: application/json" -d '{"body":"on a folder"}' \
  "$RUSTDRIVE_URL/v1/files/$root/comments"
file=$(printf 'x' | curl -fsS -H "$auth" --data-binary @- \
  "$RUSTDRIVE_URL/v1/files?uploadType=media&parentId=$root&name=comments-smoke-$$.txt" | jq -r .id)
smoke_status 404 -H "$auth" \
  "$RUSTDRIVE_URL/v1/files/$file/comments/00000000-0000-7000-8000-000000000000"

echo "comments smoke test passed"
