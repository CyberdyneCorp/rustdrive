#!/usr/bin/env bash
# Search smoke test (task 6.7): runs the example of docs/api/search.md against a running server
# and checks that it prints the documented output (name search newest first, a page token,
# metadata and label terms, the labels and metadata expansions, a syntax error's offset). Then
# checks a few error answers.
#
#   RUSTDRIVE_URL=http://127.0.0.1:8080 RUSTDRIVE_TOKEN=<access token> scripts/smoke/search.sh
#
# The token needs the rustdrive:read and rustdrive:write scopes and a personal drive (any
# non-guest user). Needs bash, curl and jq.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=scripts/smoke/lib.sh
. "$here/lib.sh"
: "${RUSTDRIVE_TOKEN:?set RUSTDRIVE_TOKEN to an access token}"
export RUSTDRIVE_URL="${RUSTDRIVE_URL:-http://127.0.0.1:8080}" RUSTDRIVE_TOKEN

smoke_run_example "$here/../../docs/api/search.md" search

auth="Authorization: Bearer $RUSTDRIVE_TOKEN"
files="$RUSTDRIVE_URL/v1/files"
smoke_status 401 -G "$files" --data-urlencode 'q=name ~ "a"'
smoke_status 400 -H "$auth" "$files"
smoke_status 400 -G -H "$auth" "$files" --data-urlencode 'q=name ~ "a"' -d trashed=true
smoke_status 400 -G -H "$auth" "$files" --data-urlencode 'q=size ~ "big"'
smoke_status 400 -G -H "$auth" "$files" --data-urlencode 'q=name ~ "a"' -d pageToken=00ff

echo "search smoke test passed"
