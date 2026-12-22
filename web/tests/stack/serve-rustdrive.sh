#!/usr/bin/env bash
# Migrates and starts `rustdrive serve --role api,worker,s3` in the background against the compose
# stack, configured from deploy/.env.local (written by deploy/pyloros/seed-dev.sh), with
# authz.backend = "pyloros" and, unless told otherwise, the fake virus scanner, IPFS on the
# compose Kubo and Arweave on arlocal; and waits until /readyz answers 200. A `sites` process
# serves published sites at <slug>.sites.localhost:8091. A second process, `rustdrive serve --role hooks` with nothing but
# its hooks settings, runs the upload hooks the node calls (hooks.spec.ts), and a fake model gateway
# (fake-gateway.ts, needs Node) answers for AI insights (insights.spec.ts). Used by the stack job in .github/workflows/web.yml; see web/README.md.
#
#   RUSTDRIVE_ENV_FILE  the env file (default deploy/.env.local)
#   RUSTDRIVE_BIN       the binary (default target/debug/rustdrive; build it with cargo build -p rustdrive)
#   STATE_DIR           where the dev master key, the log and the pid file go (default:
#                       .stack-state, git-ignored and outside target/ so cargo clean keeps it).
#                       The key must outlive the run: the stack's database keeps tenant keys
#                       wrapped with it, so a new key breaks every later upload.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
bin="${RUSTDRIVE_BIN:-$root/target/debug/rustdrive}"
state="${STATE_DIR:-$root/.stack-state}"
mkdir -p "$state"

set -a
# shellcheck source=/dev/null # written by seed-dev.sh, git-ignored
. "${RUSTDRIVE_ENV_FILE:-$root/deploy/.env.local}"
set +a

# The dev stack as deploy/README.md describes it. Credentials are the dev-only ones from compose.
export RUSTDRIVE_DATABASE__URL="${RUSTDRIVE_DATABASE__URL:-postgres://rustdrive:rustdrive@127.0.0.1:25432/rustdrive}"
export RUSTDRIVE_BLOB__ENDPOINT="${RUSTDRIVE_BLOB__ENDPOINT:-http://127.0.0.1:29000}"
export RUSTDRIVE_BLOB__ALLOW_HTTP=true
export RUSTDRIVE_BLOB__ACCESS_KEY_ID=rustdrive
export RUSTDRIVE_BLOB__SECRET_ACCESS_KEY=rustdrive-dev-secret
export RUSTDRIVE_API__LISTEN="${RUSTDRIVE_API__LISTEN:-127.0.0.1:8080}"
# The S3 endpoint, for access-keys.spec.ts (aws-cli with a key made in Settings).
export RUSTDRIVE_S3__LISTEN="${RUSTDRIVE_S3__LISTEN:-127.0.0.1:8081}"
# The worker's singletons and the api and s3 roles' LISTEN connections stay checked out
# (docs/operations.md, "Singletons"); the default pool of 10 would leave none for requests.
export RUSTDRIVE_DATABASE__MAX_CONNECTIONS="${RUSTDRIVE_DATABASE__MAX_CONNECTIONS:-20}"
# The web app is served from another origin (compose web profile on 28080, vite dev on 5173).
export RUSTDRIVE_API__CORS_ALLOWED_ORIGINS="${RUSTDRIVE_API__CORS_ALLOWED_ORIGINS:-[\"http://127.0.0.1:28080\", \"http://127.0.0.1:5173\"]}"
# Pyloros tokens carry aud rustdrive-api and roles prefixed with the service client's id.
export RUSTDRIVE_IDENTITY__AUDIENCE="$RUSTDRIVE_PYLOROS_AUDIENCE"
export RUSTDRIVE_IDENTITY__ROLES_CLIENT_ID="$RUSTDRIVE_PYLOROS_SERVICE_CLIENT_ID"
# The Pyloros ReBAC graph decides access (sharing needs it), through the service client that
# seed-dev.sh created; the worker role's outbox relay delivers what the request path could not.
export RUSTDRIVE_AUTHZ__BACKEND=pyloros
export RUSTDRIVE_AUTHZ__PYLOROS__URL="$RUSTDRIVE_PYLOROS_URL"
export RUSTDRIVE_AUTHZ__PYLOROS__CLIENT_ID="$RUSTDRIVE_PYLOROS_SERVICE_CLIENT_ID"
export RUSTDRIVE_AUTHZ__PYLOROS__CLIENT_SECRET="$RUSTDRIVE_PYLOROS_SERVICE_CLIENT_SECRET"
# File-request uploads leave quarantine through the worker's virus_scan job. The fake scanner
# flags only the EICAR test string; RUSTDRIVE_VIRUS_SCAN__BACKEND=clamav with
# RUSTDRIVE_VIRUS_SCAN__CLAMD_ADDR=127.0.0.1:23310 uses the compose clamd instead.
export RUSTDRIVE_VIRUS_SCAN__BACKEND="${RUSTDRIVE_VIRUS_SCAN__BACKEND:-fake}"
if [ "$RUSTDRIVE_VIRUS_SCAN__BACKEND" = fake ]; then
  export RUSTDRIVE_VIRUS_SCAN__ALLOW_FAKE=true
fi
# local-file KMS: development and tests only (docs/operations.md).
key="$state/rustdrive-master.key"
[ -s "$key" ] || (umask 077 && openssl rand -hex 32 > "$key")
export RUSTDRIVE_KMS__LOCAL_KEY_FILE="$key"
# The hooks role on 127.0.0.1:8082 and the token both processes share.
hooks_token="$state/hooks.token"
[ -s "$hooks_token" ] || (umask 077 && openssl rand -hex 32 > "$hooks_token")
export RUSTDRIVE_HOOKS__ENDPOINT="${RUSTDRIVE_HOOKS__ENDPOINT:-127.0.0.1:8082}"
export RUSTDRIVE_HOOKS__TOKEN_FILE="$hooks_token"
# webhooks.spec.ts delivers to a receiver on the loopback over plain HTTP: the egress
# development overrides, for this local stack only (docs/security/egress.md).
export RUSTDRIVE_EGRESS__ALLOW_HTTP=true RUSTDRIVE_EGRESS__ALLOW_PRIVATE_TARGETS=true
# Phase 6 (storage.spec.ts, publish.spec.ts): pins on the compose Kubo, archives on arlocal
# (`--profile arweave`) signed with the throwaway test wallet arlocal mints to, confirmed after
# one block, and sites served by a `sites` process at <slug>.sites.localhost.
export RUSTDRIVE_IPFS__MODE="${RUSTDRIVE_IPFS__MODE:-sidecar}"
export RUSTDRIVE_IPFS__RPC_URL="${RUSTDRIVE_IPFS__RPC_URL:-http://127.0.0.1:25001}"
export RUSTDRIVE_ARWEAVE__MODE="${RUSTDRIVE_ARWEAVE__MODE:-direct}"
export RUSTDRIVE_ARWEAVE__GATEWAY_URL="${RUSTDRIVE_ARWEAVE__GATEWAY_URL:-http://127.0.0.1:21984}"
export RUSTDRIVE_ARWEAVE__WALLET_FILE="${RUSTDRIVE_ARWEAVE__WALLET_FILE:-$root/crates/adapters/arweave/testdata/test-wallet.json}"
# The wallet's address, which API nodes query anchors by.
export RUSTDRIVE_ARWEAVE__WALLET_ADDRESS="${RUSTDRIVE_ARWEAVE__WALLET_ADDRESS:-qD5ZYn5uVZLrG3laONoq3S5kk7ONmrAe7CNOmbf8TNQ}"
export RUSTDRIVE_ARWEAVE__CONFIRMATIONS=1 RUSTDRIVE_ARWEAVE__POLL_INTERVAL_SECONDS=2
export RUSTDRIVE_SITES__DOMAIN="${RUSTDRIVE_SITES__DOMAIN:-sites.localhost}"
export RUSTDRIVE_SITES__LISTEN="${RUSTDRIVE_SITES__LISTEN:-127.0.0.1:8091}"
export RUSTDRIVE_SITES__CACHE_SECONDS=5

# AI insights (insights.spec.ts) from a fake gateway on the loopback. The address is not taken
# from the environment, so this stack can never send a file to a real one.
gateway="127.0.0.1:${RUSTDRIVE_FAKE_GATEWAY_PORT:-8092}"
export RUSTDRIVE_AI__ENABLED=true RUSTDRIVE_AI__BASE_URL="http://$gateway/v1" RUSTDRIVE_AI__ALLOW_HTTP=true
export RUSTDRIVE_AI__API_KEY=fake-gateway-key RUSTDRIVE_AI__PROVIDER_ID=fake-gateway
export RUSTDRIVE_AI__PROVIDER_NOTICE="A fake gateway on this machine, for tests. <b>Nothing</b> is stored or logged."
export RUSTDRIVE_AI__MODELS__CHAT=fake-chat RUSTDRIVE_AI__MODELS__VISION=fake-vision RUSTDRIVE_AI__MODELS__OCR=fake-ocr
node "$root/web/tests/stack/fake-gateway.ts" "$gateway" > "$state/fake-gateway.log" 2>&1 &
echo $! > "$state/fake-gateway.pid"
echo "fake model gateway: pid $(cat "$state/fake-gateway.pid"), log $state/fake-gateway.log"

env -i PATH="$PATH" HOME="$HOME" RUSTDRIVE_HOOKS__LISTEN="$RUSTDRIVE_HOOKS__ENDPOINT" \
  RUSTDRIVE_HOOKS__TOKEN_FILE="$hooks_token" RUSTDRIVE_OBSERVABILITY__METRICS_ADDR=127.0.0.1:9465 \
  "$bin" serve --role hooks > "$state/rustdrive-hooks.log" 2>&1 &
echo $! > "$state/rustdrive-hooks.pid"
echo "rustdrive serve --role hooks: pid $(cat "$state/rustdrive-hooks.pid"), log $state/rustdrive-hooks.log"

"$bin" migrate
"$bin" serve --role api,worker,s3 > "$state/rustdrive.log" 2>&1 &
echo $! > "$state/rustdrive.pid"
echo "rustdrive serve: pid $(cat "$state/rustdrive.pid"), log $state/rustdrive.log"

# The sites role gets only what it needs (database, blob storage, the KMS key file, sites.* and
# the app origins its domain is checked against): no wallet, no Pyloros secret, as an operator
# would configure it (docs/audit.md keeps arweave.wallet_file on worker nodes).
env -i PATH="$PATH" HOME="$HOME" RUSTDRIVE_DATABASE__URL="$RUSTDRIVE_DATABASE__URL" \
  RUSTDRIVE_BLOB__ENDPOINT="$RUSTDRIVE_BLOB__ENDPOINT" RUSTDRIVE_BLOB__ALLOW_HTTP=true \
  RUSTDRIVE_BLOB__ACCESS_KEY_ID="$RUSTDRIVE_BLOB__ACCESS_KEY_ID" \
  RUSTDRIVE_BLOB__SECRET_ACCESS_KEY="$RUSTDRIVE_BLOB__SECRET_ACCESS_KEY" \
  RUSTDRIVE_KMS__LOCAL_KEY_FILE="$RUSTDRIVE_KMS__LOCAL_KEY_FILE" \
  RUSTDRIVE_SITES__DOMAIN="$RUSTDRIVE_SITES__DOMAIN" RUSTDRIVE_SITES__LISTEN="$RUSTDRIVE_SITES__LISTEN" \
  RUSTDRIVE_SITES__CACHE_SECONDS="$RUSTDRIVE_SITES__CACHE_SECONDS" \
  RUSTDRIVE_API__CORS_ALLOWED_ORIGINS="$RUSTDRIVE_API__CORS_ALLOWED_ORIGINS" \
  RUSTDRIVE_OBSERVABILITY__METRICS_ADDR=127.0.0.1:9466 \
  "$bin" serve --role sites > "$state/rustdrive-sites.log" 2>&1 &
echo $! > "$state/rustdrive-sites.pid"
echo "rustdrive serve --role sites: pid $(cat "$state/rustdrive-sites.pid"), log $state/rustdrive-sites.log"

# The hooks role must be up too (a busy port or a leftover process would otherwise surface later
# as a confusing hooks.spec failure): its pid alive and its listener accepting connections.
hooks_up() {
  kill -0 "$(cat "$state/rustdrive-hooks.pid")" 2> /dev/null &&
    bash -c "exec 2> /dev/null 3<> /dev/tcp/${RUSTDRIVE_HOOKS__ENDPOINT/://}"
}

for _ in $(seq 60); do
  if curl -fsS "http://$RUSTDRIVE_API__LISTEN/readyz"; then
    echo
    if hooks_up && curl -fsS -o /dev/null "http://$RUSTDRIVE_SITES__LISTEN/readyz" &&
      curl -fsS -o /dev/null "http://$gateway/"; then
      exit 0
    fi
    if ! hooks_up; then
      echo "rustdrive serve --role hooks is not up; log:" >&2
      cat "$state/rustdrive-hooks.log" >&2
      exit 1
    fi
    sleep 2
    continue
  fi
  sleep 2
done
echo "rustdrive did not become ready; logs:" >&2
cat "$state/fake-gateway.log" >&2
cat "$state/rustdrive-sites.log" >&2
cat "$state/rustdrive.log" >&2
exit 1
