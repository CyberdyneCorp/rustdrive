#!/usr/bin/env bash
# API smoke test of the reference topology on kind (task 4.8, spec "Install the reference
# topology"), after scripts/kind_up.sh. Every api pod answers /readyz; then, spreading the calls
# over the pods so they must share state: create a folder, upload a file into it, list the folder
# and download the file, byte for byte, with the test issuer's member token.
#
#   deploy/kind/smoke.sh
#
# KIND_STATE_DIR as for kind_up.sh (default .compat/kind); KIND_SMOKE_PORT (default 18580) is the
# first local port of the per-pod port-forwards. Needs kubectl, curl, jq, openssl and cmp.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
state=${KIND_STATE_DIR:-$root/.compat/kind}
port=${KIND_SMOKE_PORT:-18580}
export PATH="$root/.compat/tools/bin:$PATH"
[ -f "$state/env" ] || { echo "smoke: $state/env not found; run scripts/kind_up.sh" >&2; exit 1; }
# shellcheck source=/dev/null
. "$state/env"
ns=$RUSTDRIVE_KIND_NAMESPACE
auth="Authorization: Bearer $(cat "$state/token")"
work=$(mktemp -d)
forwards=()
urls=()

cleanup() {
  local pid
  for pid in "${forwards[@]}"; do kill "$pid" 2>/dev/null || true; done
  rm -rf "$work"
}
trap cleanup EXIT

# forward POD: a port-forward to the pod's http port; appends its URL to `urls`.
forward() {
  local local_port=$((port + ${#urls[@]})) tries=40
  kubectl -n "$ns" port-forward "pod/$1" "$local_port:http" >"$work/forward-$1.log" 2>&1 &
  forwards+=($!)
  until curl -fs -m 2 -o /dev/null "http://127.0.0.1:$local_port/readyz"; do
    tries=$((tries - 1))
    [ "$tries" -gt 0 ] || { echo "smoke: $1 is not ready" >&2; cat "$work/forward-$1.log" >&2; exit 1; }
    sleep 0.5
  done
  urls+=("http://127.0.0.1:$local_port")
}

# api N: the URL of the Nth pod, round robin.
api() { echo "${urls[$(($1 % ${#urls[@]}))]}"; }

read -r -a pods <<<"$(kubectl -n "$ns" get pods -l app.kubernetes.io/component=api \
  --field-selector=status.phase=Running -o 'jsonpath={.items[*].metadata.name}')"
[ "${#pods[@]}" -gt 0 ] || { echo "smoke: no running api pod" >&2; exit 1; }
for pod in "${pods[@]}"; do forward "$pod"; done
echo "smoke: ${#pods[@]} api pods ready"

root_id=$(curl -fsS -H "$auth" "$(api 0)/v1/drives" \
  | jq -r '.drives[] | select(.kind == "personal") | .rootId')
folder=$(curl -fsS -H "$auth" -H "Content-Type: application/json" \
  -d "{\"name\":\"kind-smoke-$$\",\"parentId\":\"$root_id\",\"kind\":\"folder\"}" \
  "$(api 1)/v1/files" | jq -r .id)
openssl rand 1048576 >"$work/upload.bin"
file=$(curl -fsS -H "$auth" -H "Content-Type: application/octet-stream" \
  --data-binary "@$work/upload.bin" \
  "$(api 2)/v1/files?uploadType=media&parentId=$folder&name=smoke.bin" | jq -r .id)
listed=$(curl -fsS -H "$auth" "$(api 3)/v1/files?parentId=$folder" | jq -r '.files[].id')
[ "$listed" = "$file" ] || { echo "smoke: the folder lists '$listed', expected $file" >&2; exit 1; }
curl -fsS -H "$auth" -o "$work/download.bin" "$(api 4)/v1/files/$file/content"
cmp -s "$work/upload.bin" "$work/download.bin" \
  || { echo "smoke: the download differs from the upload" >&2; exit 1; }
echo "smoke: folder created, 1 MiB uploaded, listed and downloaded intact"
