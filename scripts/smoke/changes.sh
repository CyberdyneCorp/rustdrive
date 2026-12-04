#!/usr/bin/env bash
# Change-feed smoke test (task 9.4): runs the resume example of docs/api/changes.md against a
# running server and checks that it prints the five changes in commit order. Then checks that a
# tampered cursor answers 400.
#
#   RUSTDRIVE_URL=http://127.0.0.1:8080 RUSTDRIVE_TOKEN=<access token> scripts/smoke/changes.sh
#
# The token needs the rustdrive:read and rustdrive:write scopes and the drive.create_shared
# permission (any member). Needs bash, curl and jq.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
doc="$here/../../docs/api/changes.md"
: "${RUSTDRIVE_TOKEN:?set RUSTDRIVE_TOKEN to an access token}"
export RUSTDRIVE_URL="${RUSTDRIVE_URL:-http://127.0.0.1:8080}" RUSTDRIVE_TOKEN

# The fenced block between the smoke markers, without the fences.
example=$(sed -n '/<!-- smoke:resume:begin -->/,/<!-- smoke:resume:end -->/p' "$doc" | sed '/^<!--/d; /^```/d')
[ -n "$example" ] || { echo "no resume example in $doc" >&2; exit 1; }

output=$(bash -euo pipefail -c "$example")
expected='{"kind":"drive.created","name":"Feed demo"}
{"kind":"drive.updated","name":"Feed demo 1"}
{"kind":"drive.updated","name":"Feed demo 2"}
{"kind":"drive.updated","name":"Feed demo 3"}
{"kind":"drive.updated","name":"Feed demo 4"}'
if [ "$output" != "$expected" ]; then
  printf 'unexpected output:\n%s\nexpected:\n%s\n' "$output" "$expected" >&2
  exit 1
fi

auth="Authorization: Bearer $RUSTDRIVE_TOKEN"
cursor=$(curl -fsS -H "$auth" "$RUSTDRIVE_URL/v1/changes/start-cursor" | jq -r .cursor)
status=$(curl -sS -o /dev/null -w '%{http_code}' -H "$auth" "$RUSTDRIVE_URL/v1/changes?cursor=${cursor}00")
if [ "$status" != 400 ]; then
  echo "a tampered cursor answered $status, expected 400" >&2
  exit 1
fi

echo "changes smoke test passed"
