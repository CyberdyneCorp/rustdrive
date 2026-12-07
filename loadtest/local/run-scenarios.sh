#!/usr/bin/env bash
# Seeds the server at LOADTEST_URL (loadtest/seed/seed.py) and runs k6 scenarios against it,
# one report each in OUT (OUT/<scenario>.json, beside OUT/seed.json).
#
#   loadtest/local/run-scenarios.sh PROFILE OUT [SCENARIO...]
#
# PROFILE is a thresholds file; SCENARIO is listing, download or mixed (all three by default).
# Needs LOADTEST_URL, LOADTEST_TOKEN_FILE and LOADTEST_RUSTDRIVE (cluster.sh exports them), k6 on
# PATH and python3. Exits nonzero when seeding fails or any scenario misses a threshold.
set -euo pipefail

if [ "$#" -lt 2 ]; then
  echo "usage: $0 PROFILE OUT [SCENARIO...]" >&2
  exit 64
fi
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
profile=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
mkdir -p "$2"
out=$(cd "$2" && pwd)
shift 2
scenarios=("$@")
[ "${#scenarios[@]}" -gt 0 ] || scenarios=(listing download mixed)
: "${LOADTEST_URL:?set LOADTEST_URL}" "${LOADTEST_TOKEN_FILE:?set LOADTEST_TOKEN_FILE}"

python3 "$here/../seed/seed.py" --server "$LOADTEST_URL" --token-file "$LOADTEST_TOKEN_FILE" \
  --rustdrive "${LOADTEST_RUSTDRIVE:-rustdrive}" --thresholds "$profile" --out "$out/seed.json"

status=0
for scenario in "${scenarios[@]}"; do
  LOADTEST_SEED=$out/seed.json LOADTEST_THRESHOLDS=$profile LOADTEST_SUMMARY=$out/$scenario.json \
    k6 run --quiet "$here/../k6/$scenario.js" || status=1
done
exit "$status"
