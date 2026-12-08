#!/usr/bin/env bash
# Removes the phase-7 kind test environment that scripts/kind_up.sh created: the `rustdrive-p7`
# cluster (its node containers, and with them every loaded image, volume and pod) and the state
# directory (kubeconfig, tokens). Safe to run when nothing exists. Then checks that no container
# named rustdrive-p7-* is left.
#
#   scripts/kind_down.sh
#   KIND_DOWN_IMAGES=1 scripts/kind_down.sh   # also remove rustdrive:dev and rustdrive-test-tools:dev
#
# KIND_STATE_DIR as for kind_up.sh (default .compat/kind).
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cluster=rustdrive-p7
state=${KIND_STATE_DIR:-$root/.compat/kind}
export PATH="$root/.compat/tools/bin:$PATH"

command -v kind >/dev/null || { echo "kind_down: kind not found" >&2; exit 1; }
if kind get clusters 2>/dev/null | grep -qx "$cluster"; then
  # kind_up.sh kept the cluster out of ~/.kube/config: clean only its own kubeconfig.
  mkdir -p "$state"
  kind delete cluster --name "$cluster" --kubeconfig "$state/kubeconfig"
fi
rm -rf "$state"
if [ "${KIND_DOWN_IMAGES:-0}" = 1 ]; then
  docker image rm rustdrive:dev rustdrive-test-tools:dev 2>/dev/null || true
fi

left=$(docker ps -a --filter "name=^$cluster-" --format '{{.Names}}')
if [ -n "$left" ]; then
  echo "kind_down: containers left: $left" >&2
  exit 1
fi
echo "kind_down: $cluster removed"
