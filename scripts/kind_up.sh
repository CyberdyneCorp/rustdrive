#!/usr/bin/env bash
# Brings up the phase-7 kind test environment (task 4.8, decision S17): the `rustdrive-p7`
# cluster from deploy/kind/cluster.yaml, the locally built images loaded into it, the
# dependencies of deploy/kind/ (Postgres primary and delayed replica, 4-node RustFS, Vault dev,
# the test issuer) in namespace `rustdrive`, and the Helm chart with the reference topology
# (ci/reference.yaml: 3 api, 2 worker). Re-running it reuses what already exists.
#
# Phase 8 (task 8.2, decision T25) runs two shards: s0 on `postgres` (with its delayed replica
# and the catalog as the second database `rustdrive_catalog`) and s1 on `postgres-s1` (a primary
# alone). Before the chart is installed, the catalog-init Job (deploy/kind/catalog-init.yaml)
# migrates the three databases, initializes the catalog, adds s1 with `admin shard add`, and
# pre-places the test issuer's two organizations, one on each shard.
#
# Phase 9 (task 8.2, decision L19) makes both primaries logical-replication peers for online
# tenant moves: they run with `wal_level = logical` and TLS (a server certificate from a test CA
# this script generates once, Secret `postgres-tls`), and before the catalog-init Job migrates
# them it creates the `rustdrive_replication` role on each, with a pg_hba.conf that admits it
# only over TLS from the pod network. deploy/kind/postgres-peers.yaml limits the primaries'
# egress to each other; each shard's `replication_url` (Secrets `rustdrive-replication-s0` and
# `-s1`, sslmode=verify-full) goes to the worker pods (deploy/kind/helm/values.yaml).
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
# `token` and `admin-token` (a member and an admin of the organization placed on s0, from the
# test issuer), `token-s1` and `admin-token-s1` (the same subjects in the organization placed on
# s1), and `env` (KUBECONFIG, RUSTDRIVE_KIND_NAMESPACE, RUSTDRIVE_KIND_ISSUER, and
# RUSTDRIVE_KIND_ORG and RUSTDRIVE_KIND_ORG_S1, the two organizations) for other scripts.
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
# Phase 9: the replication role, where the shard servers mount their certificate, and kind's
# pod network (pg_hba.conf admits the role from there only).
replication_role=rustdrive_replication
tls_dir=/etc/postgresql/tls
pod_cidr=10.244.0.0/16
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

# ensure_test_issuer_config: the test issuer's two organizations (`org` on shard s0, `org_s1` on
# s1) and its member's and admin's subjects. The subjects must be UUIDs: the role read (authz.pyloros, answered by the test
# issuer) names accounts by UUID and gives any other subject no role, so a webhook owned by a
# `smoke-admin` could never be authorized and nothing was delivered. A ConfigMap an earlier
# run created without the subjects gets them.
ensure_test_issuer_config() {
  if ! kubectl -n "$namespace" get configmap test-issuer >/dev/null 2>&1; then
    # A fresh organization per cluster: its tenant starts empty.
    local org
    org="kind-$(date +%s)"
    kubectl -n "$namespace" create configmap test-issuer --from-literal=org="$org" \
      --from-literal=org_s1="$org-s1" --from-literal=member="$(random_uuid)" \
      --from-literal=admin="$(random_uuid)" >/dev/null
    return
  fi
  if [ -z "$(issuer_config admin)" ]; then
    kubectl -n "$namespace" patch configmap test-issuer --type merge \
      -p "{\"data\":{\"member\":\"$(random_uuid)\",\"admin\":\"$(random_uuid)\"}}" >/dev/null
  fi
  if [ -z "$(issuer_config org_s1)" ]; then
    kubectl -n "$namespace" patch configmap test-issuer --type merge \
      -p "{\"data\":{\"org_s1\":\"$(issuer_config org)-s1\"}}" >/dev/null
  fi
}

# issuer_config KEY: one key of the test-issuer ConfigMap.
issuer_config() {
  kubectl -n "$namespace" get configmap test-issuer -o "jsonpath={.data.$1}"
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
  # Phase 8: the catalog database on s0's server, and shard s1's own server.
  ensure_secret rustdrive-catalog url \
    "postgres://rustdrive:$(secret_value postgres-credentials password)@postgres:5432/rustdrive_catalog"
  ensure_secret rustdrive-database-s1 url \
    "postgres://rustdrive:$(secret_value postgres-credentials password)@postgres-s1:5432/rustdrive"
  ensure_secret rustdrive-blob secret_access_key "$(secret_value rustfs-credentials secret_key)"
  ensure_secret rustdrive-api signing_key "$(openssl rand -hex 32)"
  ensure_secret rustdrive-kms vault_token "$(secret_value vault-credentials root_token)"
  ensure_test_issuer_config
  create_replication_secrets
}

# Phase 9 (L12, L19): the replication role's password, the shard servers' TLS certificate and
# each shard's replication_url. The URL verifies the source's certificate and host name against
# the CA file the destination server mounts (the subscription connects from there).
create_replication_secrets() {
  local password query
  ensure_secret postgres-logical-replication password "$(random)"
  ensure_postgres_tls
  password=$(secret_value postgres-logical-replication password)
  query="sslmode=verify-full&sslrootcert=$tls_dir/ca.crt"
  ensure_secret rustdrive-replication-s0 url \
    "postgres://$replication_role:$password@postgres:5432/rustdrive?$query"
  ensure_secret rustdrive-replication-s1 url \
    "postgres://$replication_role:$password@postgres-s1:5432/rustdrive?$query"
}

# The test CA and one server certificate for every PostgreSQL Service (both primaries and the
# replica), created once: Secret `postgres-tls` with ca.crt, tls.crt and tls.key. The CA's key
# is discarded after signing.
ensure_postgres_tls() {
  local dir names="" host
  kubectl -n "$namespace" get secret postgres-tls >/dev/null 2>&1 && return
  for host in postgres postgres-s1 postgres-replica; do
    names+="DNS:$host,DNS:$host.$namespace.svc,DNS:$host.$namespace.svc.cluster.local,"
  done
  dir=$(mktemp -d)
  printf '%s\n' "basicConstraints = critical, CA:TRUE" "keyUsage = critical, keyCertSign, cRLSign" \
    "subjectKeyIdentifier = hash" >"$dir/ca.ext"
  printf '%s\n' "basicConstraints = critical, CA:FALSE" \
    "keyUsage = critical, digitalSignature, keyEncipherment" "extendedKeyUsage = serverAuth" \
    "authorityKeyIdentifier = keyid" "subjectAltName = ${names%,}" >"$dir/server.ext"
  openssl req -new -newkey rsa:2048 -nodes -subj "/CN=rustdrive kind test CA" \
    -keyout "$dir/ca.key" -out "$dir/ca.csr" 2>/dev/null
  openssl x509 -req -in "$dir/ca.csr" -signkey "$dir/ca.key" -days 365 -extfile "$dir/ca.ext" \
    -out "$dir/ca.crt" 2>/dev/null
  openssl req -new -newkey rsa:2048 -nodes -subj "/CN=postgres" -keyout "$dir/tls.key" \
    -out "$dir/tls.csr" 2>/dev/null
  openssl x509 -req -in "$dir/tls.csr" -CA "$dir/ca.crt" -CAkey "$dir/ca.key" \
    -set_serial "0x$(openssl rand -hex 16)" -days 365 -extfile "$dir/server.ext" \
    -out "$dir/tls.crt" 2>/dev/null
  kubectl -n "$namespace" create secret generic postgres-tls --from-file="ca.crt=$dir/ca.crt" \
    --from-file="tls.crt=$dir/tls.crt" --from-file="tls.key=$dir/tls.key" >/dev/null
  rm -rf "$dir"
  log "issued the shard servers' TLS certificate from a new test CA"
}

apply_dependencies() {
  local file
  for file in postgres postgres-s1 postgres-peers rustfs vault test-issuer; do
    kubectl -n "$namespace" apply -f "$kind_dir/$file.yaml"
  done
  for file in statefulset/postgres statefulset/postgres-replica statefulset/postgres-s1 \
    statefulset/rustfs deployment/vault deployment/test-issuer; do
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

# ensure_logical_replication POD: the shard server in POD as an online move's peer (phase 9, L12,
# L19). Creates `rustdrive_replication` (LOGIN REPLICATION, nothing else) with the password of
# the `postgres-logical-replication` Secret, grants it the published tables once the migrations
# defined rustdrive_grant_replication (migration 1204 grants them itself when the role exists
# before it runs, as here on a new cluster), puts its pg_hba.conf lines first (TLS from the pod
# network, everything else refused), and checks the server's settings.
ensure_logical_replication() {
  local answer
  # shellcheck disable=SC2016 # expanded by the pod's shell
  kubectl -n "$namespace" exec -i "$1" -c postgres -- sh -c 'psql -X -q -v ON_ERROR_STOP=1 \
    -U rustdrive -d rustdrive --set=pw="$LOGICAL_REPLICATION_PASSWORD"' <<'SQL'
SELECT 'CREATE ROLE rustdrive_replication'
WHERE NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'rustdrive_replication') \gexec
SELECT format('ALTER ROLE rustdrive_replication WITH LOGIN REPLICATION NOSUPERUSER NOCREATEDB '
              'NOCREATEROLE NOINHERIT NOBYPASSRLS PASSWORD %L', :'pw') \gexec
SELECT 'SELECT rustdrive_grant_replication()'
WHERE to_regprocedure('public.rustdrive_grant_replication(name)') IS NOT NULL \gexec
SQL
  # shellcheck disable=SC2016 # expanded by the pod's shell
  kubectl -n "$namespace" exec "$1" -c postgres -- sh -ec '
    hba=$PGDATA/pg_hba.conf
    grep -q "^hostssl rustdrive rustdrive_replication " "$hba" && exit 0
    {
      echo "# rustdrive_replication (scripts/kind_up.sh, phase 9): TLS from the pod network only"
      echo "hostnossl all rustdrive_replication all reject"
      echo "hostssl rustdrive rustdrive_replication $1 scram-sha-256"
      echo "host all rustdrive_replication all reject"
      cat "$hba"
    } >"$hba.new"
    mv "$hba.new" "$hba"' sh "$pod_cidr"
  answer=$(kubectl -n "$namespace" exec "$1" -c postgres -- psql -X -U rustdrive -d rustdrive -tA \
    -c "SELECT pg_reload_conf()" -c "SELECT concat_ws('|', current_setting('wal_level'),
      current_setting('ssl'), current_setting('max_slot_wal_keep_size'),
      (SELECT count(*) FROM pg_hba_file_rules WHERE error IS NOT NULL),
      (SELECT rolreplication AND NOT rolsuper FROM pg_roles WHERE rolname = 'rustdrive_replication'))")
  [ "$(tail -n 1 <<<"$answer")" = "logical|on|1GB|0|t" ] \
    || die "$1 answered '${answer//$'\n'/ }', expected wal_level logical, ssl on, max_slot_wal_keep_size 1GB, a valid pg_hba.conf and the replication role"
  log "$1: wal_level = logical, TLS on, rustdrive_replication admitted over TLS only"
}

# The catalog's database on shard s0's server (phase 8, T25): created here rather than by the
# primary's initdb scripts, so a cluster started before phase 8 gets it too.
ensure_catalog_database() {
  local exists
  exists=$(kubectl -n "$namespace" exec postgres-0 -c postgres -- psql -U rustdrive -d rustdrive \
    -tAc "select 1 from pg_database where datname = 'rustdrive_catalog'")
  [ "$exists" = 1 ] && return
  kubectl -n "$namespace" exec postgres-0 -c postgres -- psql -U rustdrive -d rustdrive \
    -qc "CREATE DATABASE rustdrive_catalog"
  log "created the catalog database rustdrive_catalog on postgres"
}

# The catalog-init Job (deploy/kind/catalog-init.yaml): migrations, catalog, shard s1 and the
# two pre-placed organizations. A finished Job is replaced, so a re-run checks everything again.
init_catalog() {
  kubectl -n "$namespace" delete job rustdrive-catalog-init --ignore-not-found --wait >/dev/null
  kubectl -n "$namespace" apply -f "$kind_dir/catalog-init.yaml"
  if ! kubectl -n "$namespace" wait --for=condition=complete job/rustdrive-catalog-init \
    --timeout "$timeout"; then
    kubectl -n "$namespace" logs job/rustdrive-catalog-init --all-containers >&2 || true
    die "the catalog-init Job did not complete"
  fi
  kubectl -n "$namespace" logs job/rustdrive-catalog-init -c shards >&2
}

# read_token NAME FILE: one token file of the test issuer into $state/FILE.
read_token() {
  (
    umask 077
    kubectl -n "$namespace" exec deploy/test-issuer -c tokens -- cat "/tokens/$1" >"$state/$2"
  )
}

# The issuer's URL and tokens. The tokens appear once the issuer answers; the member token of
# the s0 organization is written last.
read_issuer() {
  local host org_s1 tries=60
  host=$(kubectl -n "$namespace" get pod -l app.kubernetes.io/name=test-issuer \
    -o 'jsonpath={.items[0].status.hostIP}')
  [ -n "$host" ] || die "the test issuer has no host IP"
  issuer=http://$host:9400
  until kubectl -n "$namespace" exec deploy/test-issuer -c tokens -- test -s /tokens/token; do
    tries=$((tries - 1))
    [ "$tries" -gt 0 ] || die "the test issuer wrote no tokens"
    sleep 1
  done
  org=$(issuer_config org)
  org_s1=$(issuer_config org_s1)
  read_token token token
  read_token admin-token admin-token
  read_token "token.$org_s1" token-s1
  read_token "admin-token.$org_s1" admin-token-s1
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
export RUSTDRIVE_KIND_ORG=$org
export RUSTDRIVE_KIND_ORG_S1=$(issuer_config org_s1)
EOF
}

require_tools
create_cluster
load_images
create_secrets
apply_dependencies
check_replica
ensure_logical_replication postgres-0
ensure_logical_replication postgres-s1-0
ensure_catalog_database
read_issuer
init_catalog
write_env
if [ "${KIND_INSTALL:-1}" != 0 ]; then
  install_chart
  log "release $release ready in namespace $namespace; run deploy/kind/smoke.sh"
else
  log "dependencies ready in namespace $namespace (chart not installed)"
fi
