#!/usr/bin/env bash
# Brings up the phase-7 kind test environment (task 4.8, decision S17): the `rustdrive-p7`
# cluster from deploy/kind/cluster.yaml, the locally built images loaded into it, the
# dependencies of deploy/kind/ (Postgres primary and delayed replica, 4-node RustFS, Vault dev,
# the test issuer) in namespace `rustdrive`, and the Helm chart with the reference topology
# (ci/reference.yaml: 3 api, 2 worker). Re-running it reuses what already exists.
#
#   scripts/fetch_ops_tools.sh kind kubectl helm    # pinned tools into .compat/tools
#   KIND_BUILD=1 scripts/kind_up.sh                 # build the images too
#   deploy/kind/smoke.sh                            # the API smoke test
#   scripts/kind_down.sh                            # remove everything
#
# Environment (all optional):
#   KIND_BUILD=1          build rustdrive:dev and rustdrive-test-tools:dev from
#                         deploy/image/Dockerfile first; otherwise they must exist locally
#   KIND_INSTALL=0        stop after the dependencies (no helm install)
#   KIND_CHART            the chart directory (default deploy/helm/rustdrive)
#   KIND_STATE_DIR        kubeconfig, tokens and env file (default .compat/kind; git-ignored)
#   KIND_TIMEOUT          readiness timeout per step (default 600s)
#   KIND_ALLOW_SYSTEM_TOOLS=1  accept kind, kubectl and helm versions other than the pins of
#                         deploy/ops-tools.env (refused by default)
#
# Output in $KIND_STATE_DIR: `kubeconfig` (the cluster's own; ~/.kube/config is not touched),
# `token` and `admin-token` (a member and an admin of one organization, from the test issuer),
# and `env` (KUBECONFIG, RUSTDRIVE_KIND_NAMESPACE, RUSTDRIVE_KIND_ISSUER) for other scripts.
# Needs docker, kind, kubectl, helm, openssl and base64; tools in .compat/tools/bin win.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
kind_dir=$root/deploy/kind
cluster=rustdrive-p7
namespace=rustdrive
release=rustdrive
image=rustdrive:dev
tools_image=rustdrive-test-tools:dev
chart=${KIND_CHART:-$root/deploy/helm/rustdrive}
state=${KIND_STATE_DIR:-$root/.compat/kind}
timeout=${KIND_TIMEOUT:-600s}
export PATH="$root/.compat/tools/bin:$PATH"
export KUBECONFIG=$state/kubeconfig

log() { echo "kind_up: $*" >&2; }
die() {
  log "error: $*"
  exit 1
}

require_tools() {
  local tool
  for tool in docker kind kubectl helm openssl base64; do
    command -v "$tool" >/dev/null || die "$tool not found (scripts/fetch_ops_tools.sh kind kubectl helm)"
  done
  [ "${KIND_ALLOW_SYSTEM_TOOLS:-0}" = 1 ] && return
  require_pin kind OPS_KIND_VERSION "$(kind version)"
  require_pin kubectl OPS_KUBECTL_VERSION "$(kubectl version --client 2>/dev/null)"
  require_pin helm OPS_HELM_VERSION "$(helm version --short)"
}

# require_pin TOOL KEY OUTPUT: fails unless TOOL's version OUTPUT names the version pinned as KEY
# in deploy/ops-tools.env (decision S20; an environment variable of the same name wins).
require_pin() {
  local want=${!2:-}
  [ -n "$want" ] || want=$(sed -n "s/^$2=//p" "$root/deploy/ops-tools.env")
  [ -n "$want" ] || die "$2 is not pinned in deploy/ops-tools.env"
  printf '%s\n' "$3" | grep -Eq "(^|[^0-9.])${want//./\\.}([^0-9.]|$)" \
    || die "$1 is not $want, the pinned version: run scripts/fetch_ops_tools.sh kind kubectl helm, or set KIND_ALLOW_SYSTEM_TOOLS=1"
}

create_cluster() {
  mkdir -p "$state"
  chmod 700 "$state"
  if kind get clusters 2>/dev/null | grep -qx "$cluster"; then
    log "reusing cluster $cluster"
    kind export kubeconfig --name "$cluster" --kubeconfig "$KUBECONFIG"
  else
    kind create cluster --config "$kind_dir/cluster.yaml" --kubeconfig "$KUBECONFIG" --wait 180s
  fi
}

load_images() {
  if [ "${KIND_BUILD:-0}" = 1 ]; then
    docker build -f "$root/deploy/image/Dockerfile" --target runtime -t "$image" "$root"
    docker build -f "$root/deploy/image/Dockerfile" --target test-tools -t "$tools_image" "$root"
  fi
  local name
  for name in "$image" "$tools_image"; do
    docker image inspect "$name" >/dev/null 2>&1 \
      || die "image $name not found: build it (KIND_BUILD=1, or docker build -f deploy/image/Dockerfile)"
  done
  kind load docker-image --name "$cluster" "$image" "$tools_image"
}

# secret_value NAME KEY: one key of an existing Secret, decoded.
secret_value() {
  kubectl -n "$namespace" get secret "$1" -o "jsonpath={.data.$2}" | base64 -d
}

# ensure_secret NAME KEY VALUE [KEY VALUE ...]: creates the Secret unless it exists, so a re-run
# keeps the passwords the running dependencies were started with. Values go through files, never
# the command line.
ensure_secret() {
  local name=$1 dir args=()
  shift
  kubectl -n "$namespace" get secret "$name" >/dev/null 2>&1 && return
  dir=$(mktemp -d)
  while [ $# -gt 0 ]; do
    printf '%s' "$2" >"$dir/$1"
    args+=("--from-file=$1=$dir/$1")
    shift 2
  done
  kubectl -n "$namespace" create secret generic "$name" "${args[@]}" >/dev/null
  rm -rf "$dir"
}

random() { openssl rand -hex 24; }

# A random (version 4) UUID.
random_uuid() {
  local h
  h=$(openssl rand -hex 16)
  printf '%s-%s-4%s-8%s-%s\n' "${h:0:8}" "${h:8:4}" "${h:13:3}" "${h:17:3}" "${h:20:12}"
}

# ensure_test_issuer_config: the test issuer's organization and its member's and admin's
# subjects. The subjects must be UUIDs: the role read (authz.pyloros, answered by the test
# issuer) names accounts by UUID and gives any other subject no role, so a webhook owned by a
# `smoke-admin` could never be authorized and nothing was delivered. A ConfigMap an earlier
# run created without the subjects gets them.
ensure_test_issuer_config() {
  if ! kubectl -n "$namespace" get configmap test-issuer >/dev/null 2>&1; then
    # A fresh organization per cluster: its tenant starts empty.
    kubectl -n "$namespace" create configmap test-issuer --from-literal=org="kind-$(date +%s)" \
      --from-literal=member="$(random_uuid)" --from-literal=admin="$(random_uuid)" >/dev/null
  elif [ -z "$(kubectl -n "$namespace" get configmap test-issuer -o jsonpath='{.data.admin}')" ]; then
    kubectl -n "$namespace" patch configmap test-issuer --type merge \
      -p "{\"data\":{\"member\":\"$(random_uuid)\",\"admin\":\"$(random_uuid)\"}}" >/dev/null
  fi
}

create_secrets() {
  kubectl create namespace "$namespace" --dry-run=client -o yaml | kubectl apply -f - >/dev/null
  ensure_secret postgres-credentials password "$(random)" replication_password "$(random)"
  ensure_secret rustfs-credentials secret_key "$(random)"
  ensure_secret vault-credentials root_token "$(random)"
  ensure_secret rustdrive-database url \
    "postgres://rustdrive:$(secret_value postgres-credentials password)@postgres:5432/rustdrive"
  # For database.replica_url (decision S7), which W2-REPLICA adds to helm/values.yaml.
  ensure_secret rustdrive-database-replica url \
    "postgres://rustdrive:$(secret_value postgres-credentials password)@postgres-replica:5432/rustdrive"
  ensure_secret rustdrive-blob secret_access_key "$(secret_value rustfs-credentials secret_key)"
  ensure_secret rustdrive-api signing_key "$(openssl rand -hex 32)"
  ensure_secret rustdrive-kms vault_token "$(secret_value vault-credentials root_token)"
  ensure_test_issuer_config
}

apply_dependencies() {
  local file
  for file in postgres rustfs vault test-issuer; do
    kubectl -n "$namespace" apply -f "$kind_dir/$file.yaml"
  done
  for file in statefulset/postgres statefulset/postgres-replica statefulset/rustfs \
    deployment/vault deployment/test-issuer; do
    kubectl -n "$namespace" rollout status "$file" --timeout "$timeout"
  done
  kubectl -n "$namespace" wait --for=condition=complete job/rustfs-bucket job/vault-transit \
    --timeout "$timeout"
}

# The replica streams from the primary and applies WAL two seconds late (decision S7).
check_replica() {
  local answer
  answer=$(kubectl -n "$namespace" exec postgres-replica-0 -c postgres -- psql -U rustdrive \
    -d rustdrive -tAc "select pg_is_in_recovery(), current_setting('recovery_min_apply_delay')")
  [ "$answer" = "t|2s" ] || die "replica answered '$answer', expected 't|2s'"
  log "replica in recovery with recovery_min_apply_delay = 2s"
}

# The issuer's URL and tokens. The tokens appear once the issuer answers.
read_issuer() {
  local host tries=60
  host=$(kubectl -n "$namespace" get pod -l app.kubernetes.io/name=test-issuer \
    -o 'jsonpath={.items[0].status.hostIP}')
  [ -n "$host" ] || die "the test issuer has no host IP"
  issuer=http://$host:9400
  until kubectl -n "$namespace" exec deploy/test-issuer -c tokens -- test -s /tokens/admin-token; do
    tries=$((tries - 1))
    [ "$tries" -gt 0 ] || die "the test issuer wrote no tokens"
    sleep 1
  done
  (
    umask 077
    kubectl -n "$namespace" exec deploy/test-issuer -c tokens -- cat /tokens/token >"$state/token"
    kubectl -n "$namespace" exec deploy/test-issuer -c tokens -- cat /tokens/admin-token >"$state/admin-token"
  )
}

install_chart() {
  [ -f "$chart/Chart.yaml" ] || die "no chart at $chart (set KIND_CHART)"
  helm upgrade --install "$release" "$chart" --namespace "$namespace" \
    -f "$chart/ci/reference.yaml" -f "$kind_dir/helm/values.yaml" \
    --set-string "config.identity.issuer=$issuer" --wait --timeout "$timeout"
}

write_env() {
  cat >"$state/env" <<EOF
export KUBECONFIG=$KUBECONFIG
export RUSTDRIVE_KIND_NAMESPACE=$namespace
export RUSTDRIVE_KIND_ISSUER=$issuer
EOF
}

require_tools
create_cluster
load_images
create_secrets
apply_dependencies
check_replica
read_issuer
write_env
if [ "${KIND_INSTALL:-1}" != 0 ]; then
  install_chart
  log "release $release ready in namespace $namespace; run deploy/kind/smoke.sh"
else
  log "dependencies ready in namespace $namespace (chart not installed)"
fi
