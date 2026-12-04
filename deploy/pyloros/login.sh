#!/usr/bin/env bash
# Wrapper for login.py; see its docstring (python3 deploy/pyloros/login.py --help).
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1  # keep __pycache__ out of the repo
exec python3 "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/login.py" "$@"
