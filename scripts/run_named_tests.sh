#!/usr/bin/env bash
# Runs the named tests of one test target and fails unless every one of them ran and passed.
# A CI step built on it states exactly what it proves: a renamed or deleted test fails the step
# instead of passing with "0 passed".
#
#   scripts/run_named_tests.sh [--require VAR]... <package> <test target> <test name>...
#
# Names are exact (`--exact`): a top-level test is its function name, a test in a module is
# `module::name`.
#
# Tests that need a service return early when its environment variable is unset, and an early
# return counts as a pass. `--require VAR` fails the run up front unless VAR is non-empty, and
# any test output line starting with "skipping" or "skipped" fails it afterwards. (A service that is
# configured but unreachable makes the tests panic, which fails them anyway.)
set -euo pipefail

usage() {
  echo "usage: $0 [--require VAR]... <package> <test target> <test name>..." >&2
  exit 2
}

while [ "${1:-}" = "--require" ]; do
  [ $# -ge 2 ] || usage
  if [ -z "${!2:-}" ]; then
    echo "::error::$2 is not set; the tests that need it would skip" >&2
    exit 1
  fi
  shift 2
done
[ $# -ge 3 ] || usage
package=$1 target=$2
shift 2

log=$(mktemp)
trap 'rm -f "$log"' EXIT
cargo test --locked -p "$package" --test "$target" -- --exact --nocapture "$@" 2>&1 | tee "$log"
if grep -Eq '^skip(ping|ped)' "$log"; then
  echo "::error::a test of $package/$target skipped instead of running" >&2
  exit 1
fi
passed=$(grep -Eo '[0-9]+ passed' "$log" | awk '{ sum += $1 } END { print sum + 0 }')
if [ "$passed" -ne $# ]; then
  echo "::error::expected $# tests of $package/$target to pass, $passed did" >&2
  exit 1
fi
