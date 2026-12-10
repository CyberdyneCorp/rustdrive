# shellcheck shell=bash
# The faults run.sh injects into a Kubernetes cluster (decision S17: `kubectl delete pod
# --grace-period=0 --force` for process loss, `docker pause` on a kind node container for a
# partition, `kubectl rollout restart` for a rolling restart, `helm upgrade` to another image tag
# for an upgrade). Sourced after lib.sh. Each fault appends one line to the timeline
# (CHAOS_EVENTS).
#
# Needs CHAOS_NAMESPACE, CHAOS_RELEASE, CHAOS_RUSTFS_SELECTOR, CHAOS_CLIENT (the client pod) and
# CHAOS_WORK (a scratch directory); kubectl, jq, python3, docker for the partition, and helm and
# CHAOS_UPGRADE_TAG for the upgrade (CHAOS_CHART, the chart directory, defaults to this
# repository's deploy/helm/rustdrive).

chaos_dir=${chaos_dir:-$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)}
# The node container `chaos_partition` paused, for the exit trap to resume.
CHAOS_PAUSED=

kc() {
  kubectl -n "$CHAOS_NAMESPACE" "$@"
}

# chaos_role ROLE: the label selector of one role's pods in the release (the chart's labels).
chaos_role() {
  printf 'app.kubernetes.io/instance=%s,app.kubernetes.io/component=%s' "$CHAOS_RELEASE" "$1"
}

# chaos_live_pods SELECTOR: `name<TAB>ip<TAB>node<TAB>uid` of every ready pod that is not
# terminating. The UID tells a StatefulSet's recreated pod from the one it replaces.
chaos_live_pods() {
  kc get pods -l "$1" -o json | jq -r '.items[]
    | select(.metadata.deletionTimestamp == null)
    | select(any(.status.conditions[]?; .type == "Ready" and .status == "True"))
    | [.metadata.name, .status.podIP, .spec.nodeName, .metadata.uid] | @tsv'
}

# chaos_recovered SELECTOR WANT GONE_UID: WANT ready pods again, none of them the deleted one.
chaos_recovered() {
  local live
  live=$(chaos_live_pods "$1")
  [ "$(grep -c . <<< "$live" || true)" -ge "$2" ] || return 1
  [ -z "$3" ] || ! cut -f4 <<< "$live" | grep -qx "$3"
}

# chaos_delete POD: force-deletes the pod, no grace: the process dies as on a crash.
chaos_delete() {
  chaos_log "deleting pod $1"
  kc delete pod "$1" --grace-period=0 --force --wait=false > /dev/null 2>&1
}

# chaos_uid POD
chaos_uid() {
  kc get pod "$1" -o jsonpath='{.metadata.uid}'
}

# chaos_kill FAULT SELECTOR: kills a random ready pod of SELECTOR and waits for its replacement.
chaos_kill() {
  local fault=$1 selector=$2 pods want pod uid start ok=true
  pods=$(chaos_live_pods "$selector")
  want=$(grep -c . <<< "$pods" || true)
  if [ "$want" -eq 0 ]; then
    chaos_event "$fault" false error "no ready pod matches $selector"
    return
  fi
  read -r pod _ _ uid <<< "$(sed -n "$((RANDOM % want + 1))p" <<< "$pods")"
  start=$(date +%s)
  chaos_delete "$pod" || ok=false
  chaos_until "${CHAOS_RECOVERY_SECONDS:-300}" chaos_recovered "$selector" "$want" "$uid" || ok=false
  chaos_event "$fault" "$ok" pod "$pod" recovered_s "$(($(date +%s) - start))"
}

# chaos_holder EXCLUDE SECONDS: the worker pod holding `audit.writer`, other than EXCLUDE, found
# within SECONDS (leader.py: the metric when the pods expose it, else pg_locks).
chaos_holder() {
  local exclude=$1 deadline=$(($(date +%s) + $2)) pods=$CHAOS_WORK/workers.tsv
  local metrics=$CHAOS_WORK/metrics name
  while [ "$(date +%s)" -lt "$deadline" ]; do
    chaos_live_pods "$(chaos_role worker)" | awk -F'\t' -v x="$exclude" '$1 != x' > "$pods"
    rm -rf "$metrics" && mkdir -p "$metrics"
    while IFS=$'\t' read -r name _; do
      kubectl get --raw "/api/v1/namespaces/$CHAOS_NAMESPACE/pods/$name:${CHAOS_METRICS_PORT:-9464}/proxy/metrics" \
        > "$metrics/$name.prom" 2> /dev/null || rm -f "$metrics/$name.prom"
    done < "$pods"
    # shellcheck disable=SC2016 # expanded by the psql container's shell
    python3 -I "$chaos_dir/leader.py" sql --wait-seconds 10 |
      kc exec -i "$CHAOS_CLIENT" -c psql -- sh -c 'psql "$DATABASE_URL" -Xq' > "$CHAOS_WORK/locks.txt" 2>&1 || true
    python3 -I "$chaos_dir/leader.py" pick --pods "$pods" --locks "$CHAOS_WORK/locks.txt" --metrics "$metrics" && return 0
  done
  return 1
}

# chaos_kill_leader: kills the pod holding `audit.writer`; another worker must hold it within
# CHAOS_TAKEOVER_SECONDS (30, decision S3), and the Deployment must recover.
chaos_kill_leader() {
  local selector holder want uid start takeover ok=true
  selector=$(chaos_role worker)
  if ! holder=$(chaos_holder "" "${CHAOS_LEADER_SEARCH_SECONDS:-120}"); then
    chaos_event kill-leader false error "no worker pod held audit.writer"
    return
  fi
  want=$(chaos_live_pods "$selector" | grep -c . || true)
  uid=$(chaos_uid "$holder")
  start=$(date +%s)
  chaos_delete "$holder" || ok=false
  if chaos_holder "$holder" "${CHAOS_TAKEOVER_SECONDS:-30}" > /dev/null; then
    takeover=$(($(date +%s) - start))
    # The last sample may end past the deadline.
    [ "$takeover" -le "${CHAOS_TAKEOVER_SECONDS:-30}" ] || ok=false
  else
    takeover=none ok=false
  fi
  chaos_until "${CHAOS_RECOVERY_SECONDS:-300}" chaos_recovered "$selector" "$want" "$uid" || ok=false
  chaos_event kill-leader "$ok" pod "$holder" takeover_s "$takeover" recovered_s "$(($(date +%s) - start))"
}

# chaos_partition_node: a kind node running a worker pod and no running pod of the namespace
# outside the release, RustFS aside (the dependencies and the client pod stay reachable). A
# finished pod (a completed setup Job's) does not count.
chaos_partition_node() {
  local rustfs
  rustfs=$(kc get pods -l "$CHAOS_RUSTFS_SELECTOR" -o json | jq -c '[.items[].metadata.name]')
  comm -23 <(chaos_live_pods "$(chaos_role worker)" | cut -f3 | sort -u) \
    <(kc get pods -o json | jq -r --arg release "$CHAOS_RELEASE" --argjson rustfs "$rustfs" '.items[]
      | select(.status.phase != "Succeeded" and .status.phase != "Failed")
      | select(.metadata.labels["app.kubernetes.io/instance"] != $release)
      | select(.metadata.name as $name | $rustfs | index($name) | not)
      | .spec.nodeName // empty' | sort -u) | head -n 1 | grep .
}

# chaos_cluster_recovered: every api and worker replica ready again.
chaos_cluster_recovered() {
  local role want
  for role in api worker; do
    want=$(kc get deploy -l "$(chaos_role "$role")" -o jsonpath='{.items[0].spec.replicas}')
    chaos_recovered "$(chaos_role "$role")" "$want" "" || return 1
  done
}

# chaos_partition: pauses a kind node container for CHAOS_PARTITION_SECONDS (45: longer than the
# lock session's keepalive timeout of about 20 s, decision S3), then resumes it.
chaos_partition() {
  local node start ok=true
  if ! node=$(chaos_partition_node); then
    chaos_event partition false error "no node runs a worker pod without a dependency on it"
    return
  fi
  chaos_log "pausing node $node"
  start=$(date +%s)
  docker pause "$node" > /dev/null || ok=false
  CHAOS_PAUSED=$node
  sleep "${CHAOS_PARTITION_SECONDS:-45}"
  docker unpause "$node" > /dev/null || ok=false
  CHAOS_PAUSED=
  chaos_until "${CHAOS_RECOVERY_SECONDS:-300}" chaos_cluster_recovered || ok=false
  chaos_event partition "$ok" node "$node" recovered_s "$(($(date +%s) - start))"
}

# chaos_rollout ROLE: a rolling restart of the role's Deployment (`kubectl rollout restart`: the
# chart's surge rollout, preStop sleep and readiness drain, task 1.7), until it has completed.
chaos_rollout() {
  local selector deploy start ok=true
  selector=$(chaos_role "$1")
  deploy=$(kc get deploy -l "$selector" -o name | head -n 1)
  if [ -z "$deploy" ]; then
    chaos_event "rollout-$1" false error "no Deployment matches $selector"
    return
  fi
  chaos_log "rolling restart of $deploy"
  start=$(date +%s)
  kc rollout restart "$deploy" > /dev/null || ok=false
  kc rollout status "$deploy" --timeout="${CHAOS_RECOVERY_SECONDS:-300}s" > /dev/null || ok=false
  chaos_event "rollout-$1" "$ok" deployment "$deploy" recovered_s "$(($(date +%s) - start))"
}

# chaos_migrated_since SINCE: when the release's migration Job last completed at or after SINCE
# (its `Completed` event: helm deletes the hook Job once it succeeded), or nothing.
chaos_migrated_since() {
  kc get events -o json | jq -r --arg job "${CHAOS_MIGRATE_JOB:-$CHAOS_RELEASE-migrate}" --arg since "$1" '
    [.items[] | select(.involvedObject.kind == "Job" and .involvedObject.name == $job)
      | select(.reason == "Completed") | (.lastTimestamp // .eventTime) | select(. >= $since)]
    | max // empty'
}

# chaos_first_pod_of TAG: the creation time of the first api pod running image tag TAG.
chaos_first_pod_of() {
  kc get pods -l "$(chaos_role api)" -o json | jq -r --arg tag ":$1" '
    [.items[] | select(any(.spec.containers[]; .image | endswith($tag)))
      | .metadata.creationTimestamp] | min // empty'
}

# chaos_upgrade TAG: `helm upgrade` of the release to image tag TAG with the values it runs with,
# waiting for every Deployment (task 4.4). The pre-upgrade migration Job must have completed
# before the first api pod of the new tag was created.
chaos_upgrade() {
  local tag=$1 since start migrated first ok=true
  since=$(date -u +%Y-%m-%dT%H:%M:%SZ)
  start=$(date +%s)
  chaos_log "helm upgrade to image tag $tag"
  helm upgrade "$CHAOS_RELEASE" "${CHAOS_CHART:-$chaos_dir/../../deploy/helm/rustdrive}" \
    -n "$CHAOS_NAMESPACE" --reuse-values --set-string "image.tag=$tag" --wait \
    --timeout "${CHAOS_RECOVERY_SECONDS:-300}s" > /dev/null || ok=false
  migrated=$(chaos_migrated_since "$since")
  first=$(chaos_first_pod_of "$tag")
  # RFC 3339 times in UTC compare as strings.
  { [ -n "$migrated" ] && [ -n "$first" ] && [[ ! "$first" < "$migrated" ]]; } || ok=false
  chaos_event rollout-upgrade "$ok" tag "$tag" migrated_at "${migrated:-none}" \
    first_pod_at "${first:-none}" recovered_s "$(($(date +%s) - start))"
}

# chaos_fault NAME: api, worker, leader, rustfs, partition, rollout (of the api role) or upgrade
# (to CHAOS_UPGRADE_TAG).
chaos_fault() {
  case $1 in
    api | worker) chaos_kill "kill-$1" "$(chaos_role "$1")" ;;
    leader) chaos_kill_leader ;;
    rustfs) chaos_kill kill-rustfs "$CHAOS_RUSTFS_SELECTOR" ;;
    partition) chaos_partition ;;
    rollout) chaos_rollout api ;;
    upgrade) chaos_upgrade "${CHAOS_UPGRADE_TAG:?set CHAOS_UPGRADE_TAG}" ;;
    *) chaos_fail "unknown fault $1" ;;
  esac
}

chaos_resume_paused() {
  [ -z "$CHAOS_PAUSED" ] || docker unpause "$CHAOS_PAUSED" > /dev/null 2>&1 || true
}
