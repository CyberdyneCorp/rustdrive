#!/usr/bin/env bash
# A curl that records the credentials the server hands out (phase 7, task 3.3). run.sh puts it
# first on PATH as `curl`, so every smoke script and documented example goes through it: it runs
# SMOKE_REAL_CURL with the same arguments and stdin, prints its output unchanged, and appends
# every `token`, `secret` and `password` string of a JSON answer (share-link and file-request
# tokens, S3 secrets, app passwords) to SMOKE_NEEDLES, for scan_telemetry.py to look for in the
# server's logs and spans. Needs bash and jq.
set -uo pipefail

: "${SMOKE_REAL_CURL:?set SMOKE_REAL_CURL to the real curl}"
: "${SMOKE_NEEDLES:?set SMOKE_NEEDLES to the file collecting credentials}"

out=$(mktemp)
"$SMOKE_REAL_CURL" "$@" > "$out"
status=$?
cat "$out"
# Anything that is not JSON (downloads, status codes) records nothing.
jq -r '.. | objects | to_entries[]
  | select(.key == "token" or .key == "secret" or .key == "password")
  | .value | strings | select(length >= 6)' "$out" >> "$SMOKE_NEEDLES" 2> /dev/null
rm -f "$out"
exit "$status"
