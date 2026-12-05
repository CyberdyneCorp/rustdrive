#!/usr/bin/env bash
# File-request smoke test (task 6.7): runs the example of docs/api/file-requests.md against a
# running server and checks it prints the documented output. Then checks that an EICAR upload
# never appears while a clean one sent with it does, and a few error answers.
#
#   RUSTDRIVE_URL=http://127.0.0.1:8080 RUSTDRIVE_TOKEN=<access token> scripts/smoke/requests.sh
#
# The token needs the rustdrive:read and rustdrive:write scopes and a personal drive (any
# non-guest user). The server's worker must scan uploads (clamd, or the fake scanner). Needs
# bash, curl and jq.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=scripts/smoke/lib.sh
. "$here/lib.sh"
: "${RUSTDRIVE_TOKEN:?set RUSTDRIVE_TOKEN to an access token}"
export RUSTDRIVE_URL="${RUSTDRIVE_URL:-http://127.0.0.1:8080}" RUSTDRIVE_TOKEN

smoke_run_example "$here/../../docs/api/file-requests.md" requests

api=$RUSTDRIVE_URL
auth="Authorization: Bearer $RUSTDRIVE_TOKEN"
json="Content-Type: application/json"
root=$(curl -fsS -H "$auth" "$api/v1/drives" | jq -r '.drives[] | select(.kind == "personal") | .rootId')
folder=$(curl -fsS -H "$auth" -H "$json" \
  -d "{\"name\":\"scan-$$\",\"parentId\":\"$root\",\"kind\":\"folder\"}" "$api/v1/files" | jq -r .id)
token=$(curl -fsS -H "$auth" -H "$json" -d '{"title":"Scan"}' \
  "$api/v1/folders/$folder/requests" | jq -r .token)

# The EICAR test file and a clean one. The worker may scan them in any order, so wait for
# both verdicts: the clean file listed, and the request counting one upload, since a file
# deleted as infected stops counting. Only then must the EICAR file be absent.
# shellcheck disable=SC2016 # the EICAR string, literally: nothing in it is meant to expand
eicar='X5O!P%@AP[4\PZX54(P^)7CC)7}$EICAR-STANDARD-ANTIVIRUS-TEST-FILE!$H+H*'
printf '%s' "$eicar" | curl -fsS -o /dev/null --data-binary @- \
  "$api/v1/r/$token/uploads?name=eicar.txt&uploaderName=Scan"
printf 'clean\n' | curl -fsS -o /dev/null --data-binary @- \
  "$api/v1/r/$token/uploads?name=clean.txt&uploaderName=Scan"
sub=$(curl -fsS -H "$auth" "$api/v1/files?parentId=$folder" | jq -r '.files[0].id')
names=[]
count=2
for _ in $(seq 60); do
  names=$(curl -fsS -H "$auth" "$api/v1/files?parentId=$sub" | jq -c '[.files[].name]')
  count=$(curl -fsS -H "$auth" "$api/v1/folders/$folder/requests" | jq '.requests[0].uploadCount')
  [ "$names" != "[]" ] && [ "$count" = 1 ] && break
  sleep 1
done
if [ "$names" != '["clean.txt"]' ] || [ "$count" != 1 ]; then
  echo "after the scans the uploader's folder lists $names and the request counts $count" \
    "uploads, expected [\"clean.txt\"] and 1" >&2
  exit 1
fi

smoke_status 404 "$api/v1/r/KioqKioqKioqKioqKioqKioqKioqKioqKioqKioqKio"
smoke_status 401 -H "Authorization: Bearer $token" "$api/v1/files/$sub"
smoke_status 400 --data-binary 'x' "$api/v1/r/$token/uploads?name=a.txt"

echo "requests smoke test passed"
