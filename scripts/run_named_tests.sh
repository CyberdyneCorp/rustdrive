#!/usr/bin/env bash
# Runs the named tests of one test target and fails unless every one of them ran and passed.
# A CI step built on it states exactly what it proves: a renamed or deleted test fails the step
# instead of passing with "0 passed".
#
#   scripts/run_named_tests.sh <package> <test target> <test name>...
#
# Names are exact (`--exact`): a top-level test is its function name, a test in a module is
# `module::name`. Tests that need services skip by returning early, which counts as a pass, so
# check the services first (the CI steps do).
set -euo pipefail

if [ $# -lt 3 ]; then
  echo "usage: $0 <package> <test target> <test name>..." >&2
  exit 2
fi
package=$1 target=$2
shift 2

log=$(mktemp)
trap 'rm -f "$log"' EXIT
cargo test --locked -p "$package" --test "$target" -- --exact "$@" 2>&1 | tee "$log"
passed=$(grep -Eo '[0-9]+ passed' "$log" | awk '{ sum += $1 } END { print sum + 0 }')
if [ "$passed" -ne $# ]; then
  echo "::error::expected $# tests of $package/$target to pass, $passed did" >&2
  exit 1
fi
