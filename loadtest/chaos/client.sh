# shellcheck shell=bash
# The chaos client pod (client.yaml) as run.sh, shard_down.sh and move_under_load.sh drive it:
# the settings they share, commands in the pod, the mixed load with the upload ledger and the
# webhook receiver, and the checks after it. Sourced after lib.sh and kube.sh; run.sh's header
# lists the variables.

chaos_dir=${chaos_dir:-$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)}
repo_root=${repo_root:-$(cd "$chaos_dir/../.." && pwd)}

CHAOS_NAMESPACE=${CHAOS_NAMESPACE:-rustdrive}
CHAOS_RELEASE=${CHAOS_RELEASE:-rustdrive}
CHAOS_RUSTFS_SELECTOR=${CHAOS_RUSTFS_SELECTOR:-app.kubernetes.io/name=rustfs}
CHAOS_CLIENT=rustdrive-p7-chaos-client
CHAOS_OUT=${CHAOS_OUT:-$repo_root/.compat/chaos-out}
# shellcheck disable=SC2034 # read by lib.sh and the scripts sourcing this file
CHAOS_EVENTS=$CHAOS_OUT/timeline.jsonl
profile=${CHAOS_PROFILE:-$repo_root/loadtest/thresholds/kind.json}
parts=${CHAOS_PARTS:-2}
# The API as the client pod reaches it: the api role's Service, spread by kube-proxy.
api=${CHAOS_API_URL:-http://$CHAOS_RELEASE-api:8080}
receiver_target=http://rustdrive-p7-chaos-receiver:8080/rustdrive
# The tenant lists `run.sh up` writes in the pod (k6's LOADTEST_TENANTS, tenants.js).
# shellcheck disable=SC2034 # read by the scripts sourcing this file
TENANTS_ALL=/work/out/tenants.json
# shellcheck disable=SC2034 # read by the scripts sourcing this file
TENANTS_S0=/work/out/tenants-s0.json
mkdir -p "$CHAOS_OUT"

in_client() {
  kc exec -i "$CHAOS_CLIENT" -c client -- "$@"
}

client_running() {
  in_client true 2> /dev/null
}

in_pod() {
  in_client bash /work/repo/loadtest/chaos/in_pod.sh "$@"
}

# in_client_done JOB: whether the detached job ended (polled: a missing file is no error).
in_client_done() {
  in_client test -f "/work/out/$1.done" 2> /dev/null
}

collect() {
  in_client tar -C /work/out -cf - . | tar -xf - -C "$CHAOS_OUT"
}

# start_mixed NAME FILTER [TENANTS]: the mixed scenario in the background, with the profile
# passed through the jq FILTER (written to the pod as /work/out/NAME-profile.json) and, when
# given, the tenants list TENANTS in the pod.
start_mixed() {
  local pod_profile=/work/out/$1-profile.json
  jq "$2" "$profile" | in_client sh -c "cat > $pod_profile"
  in_client env CHAOS_PROFILE="$pod_profile" CHAOS_TENANTS="${3:-}" \
    bash /work/repo/loadtest/chaos/in_pod.sh mixed "$api" "$parts"
}

# start_ledger: the upload ledger and the webhook subscription in a fresh folder of the admin
# token's organization.
start_ledger() {
  local folder subscription
  folder=$(in_client python3 -I /work/repo/loadtest/chaos/ledger.py prepare --api "$api" \
    --token-file /work/admin.token --name "chaos-$(date -u +%Y%m%dT%H%M%S)")
  subscription=$(in_client python3 -I /work/repo/loadtest/chaos/webhooks.py setup --api "$api" \
    --token-file /work/admin.token --folder "$folder" --target "$receiver_target" \
    --receiver http://127.0.0.1:8080)
  echo "$subscription" > "$CHAOS_WORK/subscription"
  chaos_log "ledger folder $folder, webhook subscription $subscription"
  in_pod ledger "$api" "$folder"
}

# start_load: the ledger and the profile's mixed scenario.
start_load() {
  start_ledger
  in_pod mixed "$api" "$parts"
}

stop_load() {
  chaos_log "waiting for the mixed scenario to end"
  chaos_until "${CHAOS_MIXED_TIMEOUT:-3600}" in_client_done mixed || chaos_log "the mixed scenario did not end"
  in_client touch /work/out/ledger.stop
  chaos_until 300 in_client_done ledger || chaos_log "the ledger did not stop"
}

# audit_results: `org_id<TAB>exit code` of `rustdrive admin audit verify` for every organization
# the catalog places, on whichever shard holds it, run in an API pod (the image's binary with the
# pod's configuration).
audit_results() {
  local pod orgs tenant status
  pod=$(chaos_live_pods "$(chaos_role api)" | head -n 1 | cut -f1)
  orgs=$(kc exec "$pod" -c rustdrive -- rustdrive admin tenant list | awk 'NR > 1 { print $1 }')
  for tenant in $orgs; do
    status=0
    kc exec "$pod" -c rustdrive -- rustdrive admin audit verify --tenant "$tenant" >> "$CHAOS_OUT/audit.txt" 2>&1 || status=$?
    printf '%s\t%s\n' "$tenant" "$status"
  done
}

# verify: the ledger's uploads download intact, each reached the webhook receiver once, and every
# tenant's audit chain verifies.
verify() {
  chaos_log "verifying the ledger"
  in_client python3 -I /work/repo/loadtest/chaos/ledger.py verify --api "$api" --token-file /work/admin.token \
    --ledger /work/out/ledger.jsonl --out /work/out/ledger-verify.json || true
  chaos_log "checking webhook deliveries"
  in_client python3 -I /work/repo/loadtest/chaos/webhooks.py check --api "$api" --token-file /work/admin.token \
    --subscription "$(cat "$CHAOS_WORK/subscription")" --receiver http://127.0.0.1:8080 \
    --ledger /work/out/ledger.jsonl --timeout "${CHAOS_DELIVERY_TIMEOUT:-900}" --out /work/out/webhooks.json || true
  collect
  chaos_log "verifying the audit chains"
  # A failed tenant query leaves audit.tsv empty or partial, which fails the audit verdict; the
  # report is still written.
  audit_results > "$CHAOS_OUT/audit.tsv" || chaos_log "listing or verifying the tenants failed"
}
