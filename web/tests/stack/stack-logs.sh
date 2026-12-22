#!/usr/bin/env bash
# Prints the compose stack's state and logs and rustdrive's log, after a failed stack job
# (.github/workflows/web.yml). Keeps going past a failing command, to print as much as it can.
#
#   STATE_DIR  the directory given to serve-rustdrive.sh (holds rustdrive.log and
#              rustdrive-hooks.log, rustdrive-sites.log and fake-gateway.log)
set -u

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
docker compose -f "$root/deploy/compose.yaml" ps -a
docker compose -f "$root/deploy/compose.yaml" logs --no-color --tail 300
cat "${STATE_DIR:?}/rustdrive.log"
cat "$STATE_DIR/rustdrive-hooks.log"
cat "$STATE_DIR/rustdrive-sites.log"
cat "$STATE_DIR/fake-gateway.log"
