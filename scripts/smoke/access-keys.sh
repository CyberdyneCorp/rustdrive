#!/usr/bin/env bash
# Access keys smoke test (task 1.7): runs the example of docs/access-keys.md against a running
# server and checks that it prints the documented output (create an S3 key and an app password,
# list them without secrets, revoke). Then checks the refusals: no token 401, a malformed key ID
# 400, an unknown one 404, a scope root nobody issued 404, another user's key 404 to a member,
# and an admin revoking a member's app password.
#
#   RUSTDRIVE_URL=http://127.0.0.1:8080 RUSTDRIVE_TOKEN=<member token> \
#   RUSTDRIVE_ADMIN_TOKEN=<admin token> scripts/smoke/access-keys.sh
#
# RUSTDRIVE_TOKEN needs the rustdrive:read and rustdrive:write scopes and the member (or admin)
# role; RUSTDRIVE_ADMIN_TOKEN the admin role and the rustdrive:admin scope, in the same
# organization. Needs bash, curl and jq.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=scripts/smoke/lib.sh
. "$here/lib.sh"
: "${RUSTDRIVE_TOKEN:?set RUSTDRIVE_TOKEN to a member access token}"
: "${RUSTDRIVE_ADMIN_TOKEN:?set RUSTDRIVE_ADMIN_TOKEN to an admin access token}"
export RUSTDRIVE_URL="${RUSTDRIVE_URL:-http://127.0.0.1:8080}" RUSTDRIVE_TOKEN RUSTDRIVE_ADMIN_TOKEN

api="$RUSTDRIVE_URL/v1/access-keys"
auth="Authorization: Bearer $RUSTDRIVE_TOKEN"
# Keys left by an earlier, interrupted run stay out of the final count.
before=$(curl -fsS -H "$auth" "$api" | jq '.keys | length')

smoke_run_example "$here/../../docs/access-keys.md" access-keys

admin="Authorization: Bearer $RUSTDRIVE_ADMIN_TOKEN"
json="Content-Type: application/json"
smoke_status 401 "$api"
smoke_status 400 -X DELETE -H "$auth" "$api/not-a-key"
smoke_status 404 -X DELETE -H "$auth" "$api/RDKAAAAAAAAAAAAAAAAA"
smoke_status 404 -H "$auth" -H "$json" "$api" \
  -d '{"kind":"s3","label":"x","rootId":"00000000-0000-0000-0000-00000000beef"}'

# The admin's own key is not the member's to revoke.
admins=$(curl -fsS -H "$admin" -H "$json" "$api" -d '{"kind":"s3","label":"ops"}' | jq -r .key.id)
smoke_status 404 -X DELETE -H "$auth" "$api/$admins"
smoke_status 204 -X DELETE -H "$admin" "$api/$admins"

# The example left the member's app password (the newest "laptop"); a tenant admin revokes it.
laptop=$(curl -fsS -H "$auth" "$api" | jq -r 'first(.keys[] | select(.label == "laptop")) | .id')
smoke_status 204 -X DELETE -H "$admin" "$api/$laptop"
left=$(curl -fsS -H "$auth" "$api" | jq '.keys | length')
[ "$left" = "$before" ] || { echo "the member lists $left credentials, $before before" >&2; exit 1; }

echo "access keys smoke test passed"
