#!/usr/bin/env bash
# What storage quotas cost an upload (quotas task 3.9): 200 concurrent uploads into one
# organization (loadtest/k6/quota_uploads.js) with a plan table ("on") and without one ("off"),
# ROUNDS times each (5 by default) in alternating order, each time on a fresh cluster and
# database (cluster.sh). compare_overhead.py then compares the median p95 of the two and fails
# when quotas add more than 10 %.
#
#   cargo build --release -p rustdrive --bin rustdrive --example test_issuer
#   loadtest/local/quota-overhead.sh OUT [ROUNDS]
#
# An upload's time runs from the request to its 201, which waits for the commit. "off" is an
# installation that configures no plan: nothing is refused, but the usage counters are kept all
# the same (they always are), so the difference is the enforcement, not the metering.
#
# Needs what cluster.sh needs (LOADTEST_ADMIN_DATABASE_URL, LOADTEST_BLOB_ENDPOINT) and k6 on
# PATH (scripts/fetch_ops_tools.sh k6). OUT gets one report per run (on-1.json, off-1.json, ...)
# and report.json. Exits nonzero when a run had an error or the overhead is over the limit.
set -euo pipefail

if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then
  echo "usage: $0 OUT [ROUNDS]" >&2
  exit 64
fi
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
mkdir -p "$1"
out=$(cd "$1" && pwd)
rounds=${2:-5}
# The scenario reads nothing seeded.
echo '{}' > "$out/seed.json"

# run MODE ROUND: one k6 run on a fresh cluster; 1 TiB per organization when MODE is "on".
run() {
  local plan=()
  [ "$1" = off ] || plan=(RUSTDRIVE_QUOTAS__PLANS__FREE__STORAGE_BYTES=1099511627776)
  echo "=== round $2, quotas $1" >&2
  env "${plan[@]+"${plan[@]}"}" "$here/cluster.sh" -- env \
    LOADTEST_SEED="$out/seed.json" LOADTEST_THRESHOLDS="$here/../thresholds/quotas.json" \
    LOADTEST_SUMMARY="$out/$1-$2.json" k6 run --quiet "$here/../k6/quota_uploads.js"
}

for round in $(seq 1 "$rounds"); do
  # Alternating which goes first, so a machine that slows down or speeds up favours neither.
  if [ $((round % 2)) -eq 1 ]; then modes=(off on); else modes=(on off); fi
  for mode in "${modes[@]}"; do run "$mode" "$round"; done
done

python3 -I "$here/../k6/lib/compare_overhead.py" --limit-percent 10 --out "$out/report.json" \
  --off "$out"/off-*.json --on "$out"/on-*.json
