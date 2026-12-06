#!/usr/bin/env bash
# litmus against the WebDAV endpoint (phase-4a task 3.5): serves a node with tests/s3/serve.sh,
# creates an app password for the member and runs litmus' basic, copymove, props and locks
# suites in the member's personal drive (/dav/personal/). Every test must pass, none may be
# skipped (tests/webdav/README.md).
#
#   cargo build -p rustdrive --bin rustdrive --example test_issuer
#   COMPAT_DATABASE_URL=... COMPAT_BLOB_ENDPOINT=... LITMUS=/opt/litmus/bin/litmus \
#     tests/webdav/run.sh
#
# LITMUS: the litmus program (default `litmus` on the PATH), built from the tarball pinned in
# .github/workflows/compat.yml. LITMUS_TESTS overrides the suites. See tests/s3/serve.sh for
# the server's variables.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=tests/s3/serve.sh
. "$here/../s3/serve.sh"
litmus=${LITMUS:-litmus}
command -v "$litmus" > /dev/null || { echo "litmus not found: set LITMUS" >&2; exit 1; }

compat_serve
read -r user password < <(compat_credential "$RUSTDRIVE_TOKEN" webdav litmus)

# litmus creates and removes its own `litmus/` collection below the URL, and writes debug.log
# and child.log to the working directory.
cd "$compat_work"
TESTS=${LITMUS_TESTS:-basic copymove props locks} \
  "$litmus" "$COMPAT_DAV_URL/dav/personal/" "$user" "$password" | tee "$compat_work/litmus.log"
# litmus exits non-zero on a failure; a skipped suite (a failed prerequisite) is a failure too.
if grep -Eq 'SKIPPED|FAIL' "$compat_work/litmus.log"; then
  echo "litmus reported failures or skipped tests" >&2
  exit 1
fi
echo "litmus passed"
