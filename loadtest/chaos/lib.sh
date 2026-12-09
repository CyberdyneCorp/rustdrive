# shellcheck shell=bash
# Shared by run.sh (kind) and local.sh: logging, polling and the fault timeline. Sourced.
#
# CHAOS_EVENTS is the timeline: one JSON line per injected fault, with `ok` (verdict.py timeline).

chaos_log() {
  printf '[chaos %s] %s\n' "$(date -u +%H:%M:%S)" "$*" >&2
}

chaos_fail() {
  chaos_log "FAIL: $*"
  exit 1
}

# chaos_until SECONDS COMMAND...: runs COMMAND every second until it succeeds; 1 on timeout.
chaos_until() {
  local deadline=$(($(date +%s) + $1))
  shift
  until "$@"; do
    [ "$(date +%s)" -lt "$deadline" ] || return 1
    sleep 1
  done
}

# chaos_event FAULT OK [NAME VALUE]...: appends a timeline line; OK is true or false, values are
# strings.
chaos_event() {
  local fault=$1 ok=$2
  shift 2
  local args=(--arg fault "$fault" --argjson ok "$ok" --arg at "$(date -u +%Y-%m-%dT%H:%M:%SZ)")
  # shellcheck disable=SC2016 # jq variables
  local filter='{fault: $fault, ok: $ok, at: $at}'
  while [ "$#" -ge 2 ]; do
    args+=(--arg "$1" "$2")
    filter="$filter + {\"$1\": \$$1}"
    shift 2
  done
  jq -nc "${args[@]}" "$filter" >> "$CHAOS_EVENTS"
}

# chaos_settle: the pause between two faults, so each one hits a recovered system.
chaos_settle() {
  sleep "${CHAOS_SETTLE_SECONDS:-30}"
}
