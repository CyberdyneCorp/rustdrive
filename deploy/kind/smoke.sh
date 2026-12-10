#!/usr/bin/env bash
# API smoke test of the reference topology on kind (task 4.8, spec "Install the reference
# topology"), after scripts/kind_up.sh. Every replica of the api Deployment runs and answers
# /readyz; then, spreading the calls over the pods so they must share state: create a folder,
# upload a file into it, list the folder and download the file, byte for byte, with the test
# issuer's member token. The list and the download echo the upload's X-Rustdrive-Consistency
# token (decision S7): without it a read may go to the replica, which applies WAL 2 s late. A
# server without replica reads sends no token, and then none is echoed.
#
# Phase 8 (task 8.2): the flow runs twice, once for the organization kind_up.sh pre-placed on
# shard s0 (`token`) and once for the one on s1 (`token-s1`); afterwards `rustdrive admin tenant
# show`, run in an api pod, must report each organization active on its shard.
#
# Phase 9 (task 8.2, decision L19): each shard server reaches the other with its replication URL
# over verified TLS as rustdrive_replication and is refused without TLS; the NetworkPolicy keeps
# the shard servers from reaching anything but each other (a pod it does not select reaches
# RustFS, a shard server does not); and `rustdrive admin shard check-replication` passes both
# ways (s0 to s1, s1 to s0) in a worker pod, the pods that hold the replication URLs.
#
#   deploy/kind/smoke.sh
#
# KIND_STATE_DIR as for kind_up.sh (default .compat/kind); KIND_SMOKE_PORT (default 18580) is the
# first local port of the per-pod port-forwards. Needs kubectl, curl, jq, openssl, base64 and
# cmp, and RUSTDRIVE_KIND_ORG and RUSTDRIVE_KIND_ORG_S1 in $KIND_STATE_DIR/env (kind_up.sh
# writes them).
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
state=${KIND_STATE_DIR:-$root/.compat/kind}
port=${KIND_SMOKE_PORT:-18580}
export PATH="$root/.compat/tools/bin:$PATH"
[ -f "$state/env" ] || { echo "smoke: $state/env not found; run scripts/kind_up.sh" >&2; exit 1; }
# shellcheck source=/dev/null
. "$state/env"
ns=$RUSTDRIVE_KIND_NAMESPACE
: "${RUSTDRIVE_KIND_ORG:?run scripts/kind_up.sh again: $state/env names no organizations}"
: "${RUSTDRIVE_KIND_ORG_S1:?run scripts/kind_up.sh again: $state/env names no organizations}"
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

# consistency_header FILE: the curl -H argument echoing the last X-Rustdrive-Consistency of the
# response headers in FILE. Without one it is the bare name, which makes curl send nothing.
consistency_header() {
  local token
  token=$(tr -d '\r' <"$1" | awk 'tolower($1) == "x-rustdrive-consistency:" { t = $2 } END { print t }')
  echo "X-Rustdrive-Consistency:${token:+ $token}"
}

# api N: the URL of the Nth pod, round robin.
api() { echo "${urls[$(($1 % ${#urls[@]}))]}"; }

expected=$(kubectl -n "$ns" get deploy -l app.kubernetes.io/component=api \
  -o 'jsonpath={.items[0].spec.replicas}')
[ "${expected:-0}" -gt 0 ] || { echo "smoke: no api Deployment with replicas" >&2; exit 1; }
read -r -a pods <<<"$(kubectl -n "$ns" get pods -l app.kubernetes.io/component=api \
  --field-selector=status.phase=Running -o 'jsonpath={.items[*].metadata.name}')"
[ "${#pods[@]}" -ge "$expected" ] \
  || { echo "smoke: ${#pods[@]} api pods running, the Deployment wants $expected" >&2; exit 1; }
for pod in "${pods[@]}"; do forward "$pod"; done
echo "smoke: ${#pods[@]} api pods ready"

# flow TOKEN_FILE LABEL: the folder, upload, list and download flow as one member, spread over
# the pods.
flow() {
  local auth root_id folder file consistency listed
  auth="Authorization: Bearer $(cat "$1")"
  root_id=$(curl -fsS -H "$auth" "$(api 0)/v1/drives" \
    | jq -r '.drives[] | select(.kind == "personal") | .rootId')
  folder=$(curl -fsS -H "$auth" -H "Content-Type: application/json" \
    -d "{\"name\":\"kind-smoke-$$\",\"parentId\":\"$root_id\",\"kind\":\"folder\"}" \
    "$(api 1)/v1/files" | jq -r .id)
  openssl rand 1048576 >"$work/upload.bin"
  file=$(curl -fsS -D "$work/upload.headers" -H "$auth" \
    -H "Content-Type: application/octet-stream" --data-binary "@$work/upload.bin" \
    "$(api 2)/v1/files?uploadType=media&parentId=$folder&name=smoke.bin" | jq -r .id)
  consistency=$(consistency_header "$work/upload.headers")
  listed=$(curl -fsS -H "$auth" -H "$consistency" "$(api 3)/v1/files?parentId=$folder" \
    | jq -r '.files[].id')
  [ "$listed" = "$file" ] || { echo "smoke: $2: the folder lists '$listed', expected $file" >&2; exit 1; }
  curl -fsS -H "$auth" -H "$consistency" -o "$work/download.bin" "$(api 4)/v1/files/$file/content"
  cmp -s "$work/upload.bin" "$work/download.bin" \
    || { echo "smoke: $2: the download differs from the upload" >&2; exit 1; }
  echo "smoke: $2: folder created, 1 MiB uploaded, listed and downloaded intact"
}

# placed ORG SHARD: the catalog places ORG on SHARD and its tenant is active there (its first
# request provisioned it on the shard it was pre-placed on).
placed() {
  local shown
  shown=$(kubectl -n "$ns" exec "${pods[0]}" -c rustdrive -- rustdrive admin tenant show --org "$1")
  if ! grep -Eq "^shard +$2\$" <<<"$shown" || ! grep -Eq '^state +active$' <<<"$shown"; then
    echo "smoke: $1 is not active on $2:" >&2
    echo "$shown" >&2
    exit 1
  fi
  echo "smoke: $1 is active on shard $2"
}

# in_server POD CMD...: CMD in POD's postgres container, with stdin (phase 9).
in_server() {
  local pod=$1
  shift
  kubectl -n "$ns" exec -i "$pod" -c postgres -- "$@"
}

# peer_path POD SECRET: POD's server reaches the source of SECRET's replication URL over
# verified TLS as rustdrive_replication (an online move's subscription path), and not without
# TLS. The URL goes through stdin, never a command line.
peer_path() {
  local url answer query='SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()'
  url=$(kubectl -n "$ns" get secret "$2" -o 'jsonpath={.data.url}' | base64 -d)
  # shellcheck disable=SC2016 # expanded by the pod's shell
  answer=$(printf '%s\n' "$url" | in_server "$1" sh -c \
    'IFS= read -r url; PGCONNECT_TIMEOUT=5 psql "$url" -XtAc "$0"' "$query" 2>&1) || true
  [ "$answer" = t ] || { echo "smoke: $1 cannot reach $2's server over TLS: $answer" >&2; exit 1; }
  # Refused by the hostnossl reject line, not by anything else (a wrong password, no server).
  # shellcheck disable=SC2016 # expanded by the pod's shell
  answer=$(printf '%s\n' "${url%%\?*}?sslmode=disable" | in_server "$1" sh -c \
    'IFS= read -r url; PGCONNECT_TIMEOUT=5 psql "$url" -XtAc "SELECT 1"' 2>&1) || true
  grep -q 'pg_hba.conf rejects connection' <<<"$answer" || {
    echo "smoke: $2's server did not refuse plaintext by pg_hba.conf: $answer" >&2
    exit 1
  }
  echo "smoke: $1 reaches $2's server over verified TLS only"
}

# isolated: the shard servers' egress is each other and DNS (deploy/kind/postgres-peers.yaml).
# The replica, which the policy does not select, reaches RustFS; neither primary does.
isolated() {
  local health=http://rustfs:9000/health/ready pod
  in_server postgres-replica-0 wget -q -T 5 -O /dev/null "$health" </dev/null \
    || { echo "smoke: the replica cannot reach $health (the control case)" >&2; exit 1; }
  for pod in postgres-0 postgres-s1-0; do
    if in_server "$pod" wget -q -T 5 -O /dev/null "$health" </dev/null 2>/dev/null; then
      echo "smoke: $pod reaches $health: the NetworkPolicy is not enforced" >&2
      exit 1
    fi
  done
  echo "smoke: the shard servers reach each other only"
}

# check_replication FROM TO: the online move's prerequisites probe, in a worker pod.
check_replication() {
  local worker shown
  worker=$(kubectl -n "$ns" get pods -l app.kubernetes.io/component=worker \
    --field-selector=status.phase=Running -o 'jsonpath={.items[0].metadata.name}')
  [ -n "$worker" ] || { echo "smoke: no running worker pod" >&2; exit 1; }
  if ! shown=$(kubectl -n "$ns" exec "$worker" -c rustdrive -- \
    rustdrive admin shard check-replication "$1" "$2" 2>&1); then
    echo "smoke: check-replication $1 $2 failed:" >&2
    echo "$shown" >&2
    exit 1
  fi
  echo "smoke: an online move from $1 to $2 is possible (check-replication)"
}

flow "$state/token" "tenant on s0"
flow "$state/token-s1" "tenant on s1"
placed "$RUSTDRIVE_KIND_ORG" s0
placed "$RUSTDRIVE_KIND_ORG_S1" s1
peer_path postgres-s1-0 rustdrive-replication-s0
peer_path postgres-0 rustdrive-replication-s1
isolated
check_replication s0 s1
check_replication s1 s0
