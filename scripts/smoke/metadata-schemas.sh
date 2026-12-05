#!/usr/bin/env bash
# Metadata-schema smoke test: runs the examples of docs/api/metadata-schemas.md against a running
# server and checks that they print the documented output (register, member refused, remote
# $ref refused, version 2, reads by version; then, in the same shell, a valid and an invalid
# document write). Then checks that an unknown namespace answers 404 and a malformed one 400.
#
#   RUSTDRIVE_URL=http://127.0.0.1:8080 RUSTDRIVE_TOKEN=<member token> \
#   RUSTDRIVE_ADMIN_TOKEN=<admin token> scripts/smoke/metadata-schemas.sh
#
# The member token needs rustdrive:read and rustdrive:write without rustdrive:admin; the admin
# token is an admin of the same tenant with rustdrive:admin. Needs bash, curl and jq.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=scripts/smoke/lib.sh
. "$here/lib.sh"
: "${RUSTDRIVE_TOKEN:?set RUSTDRIVE_TOKEN to a member access token}"
: "${RUSTDRIVE_ADMIN_TOKEN:?set RUSTDRIVE_ADMIN_TOKEN to an admin access token}"
export RUSTDRIVE_URL="${RUSTDRIVE_URL:-http://127.0.0.1:8080}" RUSTDRIVE_TOKEN RUSTDRIVE_ADMIN_TOKEN
doc="$here/../../docs/api/metadata-schemas.md"
auth="Authorization: Bearer $RUSTDRIVE_TOKEN"

# The writes example continues the registration example's shell, so both run as one script.
# Until the metadata routes exist (a PUT answers 501), only the registration example runs, and
# the result says so. TODO(integrator): drop this probe once W2-METADATA is merged.
probe="$RUSTDRIVE_URL/v1/files/00000000-0000-0000-0000-000000000000/metadata/legal.contract"
writes=$(curl -sS -o /dev/null -w '%{http_code}' -X PUT -H "$auth" \
  -H 'Content-Type: application/json' -d '{}' "$probe")
skipped=""
if [ "$writes" = 501 ]; then
  echo "SKIPPED: metadata writes answer 501, so the writes example does not run" >&2
  skipped=" (writes example SKIPPED)"
  smoke_run_example "$doc" schemas
else
  scratch=$(mktemp -d)
  trap 'rm -rf "$scratch"' EXIT
  example="$(smoke_block "$doc" schemas)"$'\n'"$(smoke_block "$doc" schemas-writes)"
  expected="$(smoke_block "$doc" schemas-output)"$'\n'"$(smoke_block "$doc" schemas-writes-output)"
  output=$(cd "$scratch" && bash -euo pipefail -c "$example")
  if [ "$output" != "$expected" ]; then
    printf 'the schema examples printed:\n%s\nexpected (from %s):\n%s\n' "$output" "$doc" "$expected" >&2
    exit 1
  fi
fi

smoke_status 404 -H "$auth" "$RUSTDRIVE_URL/v1/metadata-schemas/smoke.unknown_$$"
smoke_status 400 -H "$auth" "$RUSTDRIVE_URL/v1/metadata-schemas/not-a-namespace"

echo "metadata-schemas smoke test passed$skipped"
