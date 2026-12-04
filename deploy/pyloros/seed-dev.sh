#!/usr/bin/env bash
# Wrapper for seed_dev.py; see its docstring (python3 deploy/pyloros/seed_dev.py --help).
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1  # keep __pycache__ out of the repo
exec python3 "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/seed_dev.py" "$@"
