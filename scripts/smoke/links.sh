#!/usr/bin/env bash
# Share-link smoke test: runs the example of docs/api/share-links.md against a running server
# and checks that it prints the documented output (password, browse, capped download, list
# without token, revoke). Then checks that an unknown token answers 404 and a malformed one too.
#
#   RUSTDRIVE_URL=http://127.0.0.1:8080 RUSTDRIVE_TOKEN=<access token> scripts/smoke/links.sh
#
# The token needs the rustdrive:read and rustdrive:write scopes. Needs bash, curl and jq.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=scripts/smoke/lib.sh
. "$here/lib.sh"
: "${RUSTDRIVE_TOKEN:?set RUSTDRIVE_TOKEN to an access token}"
export RUSTDRIVE_URL="${RUSTDRIVE_URL:-http://127.0.0.1:8080}" RUSTDRIVE_TOKEN

smoke_run_example "$here/../../docs/api/share-links.md" links

smoke_status 404 "$RUSTDRIVE_URL/v1/s/KioqKioqKioqKioqKioqKioqKioqKioqKioqKioqKio"
smoke_status 404 "$RUSTDRIVE_URL/v1/s/not-a-token"

echo "links smoke test passed"
