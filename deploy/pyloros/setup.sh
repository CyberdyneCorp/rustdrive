#!/usr/bin/env bash
# Registers Rustdrive's scopes, protected resources, clients, roles, permissions and ReBAC model
# in Pyloros (idempotent). See docs/pyloros.md.
# Usage: deploy/pyloros/setup.sh [--env-file PATH] [--pyloros-url URL] [--web-redirect-uri URI ...]
#                                [--rotate-service-secret] [--cli-admin-scope on|off] [--model-file PATH] [--check]
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1  # keep __pycache__ out of the repo
exec python3 "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/setup.py" "$@"
