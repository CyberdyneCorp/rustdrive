#!/usr/bin/env bash
# Starts the compose `web` profile (the built app on http://127.0.0.1:28080) with the client ID
# from deploy/.env.local, written by deploy/pyloros/seed-dev.sh. Used by the stack job in
# .github/workflows/web.yml; see web/README.md.
#
#   RUSTDRIVE_ENV_FILE  the env file (default deploy/.env.local)
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
set -a
# shellcheck source=/dev/null # written by seed-dev.sh, git-ignored
. "${RUSTDRIVE_ENV_FILE:-$root/deploy/.env.local}"
set +a
# Recreated every time: the container bind-mounts web/build, and `npm run build` replaces that
# directory, so a container started before the last build would serve the old, emptied one.
exec docker compose -f "$root/deploy/compose.yaml" --profile web up -d --wait --force-recreate web
