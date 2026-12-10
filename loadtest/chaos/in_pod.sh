#!/usr/bin/env bash
# What run.sh runs inside the client pod (loadtest/chaos/client.yaml) through `kubectl exec`.
#
#   in_pod.sh scenario NAME API PARTS  a k6 scenario (loadtest/k6/NAME.js) as PARTS processes,
#                                      merged into OUT/NAME.json; exits as merge_summaries.py
#   in_pod.sh mixed API PARTS          the mixed scenario, in the background of a chaos run
#   in_pod.sh ledger API FOLDER        ledger.py upload until OUT/ledger.stop exists
#   in_pod.sh probe API TOKEN          probe.py run as the member of /work/TOKEN until
#                                      OUT/probe.stop exists, into OUT/probe.jsonl (phase 8)
#
# CHAOS_TENANTS, when set, is the k6 scenarios' tenant list (LOADTEST_TENANTS, written by
# `run.sh up`). `mixed`, `ledger` and `probe` are started detached (setsid), so a dropped exec stream stops nothing;
# each leaves OUT/<job>.done when it ends. Layout (copied by run.sh): /work/repo (loadtest/,
# tests/events/, docs/api/), /work/bin/{k6,rustdrive}, /work/{member,admin}.token, OUT=/work/out;
# CHAOS_POD_ROOT moves /work elsewhere (to try the script outside a pod).
set -euo pipefail

root=${CHAOS_POD_ROOT:-/work}
repo=$root/repo
out=$root/out
profile=${CHAOS_PROFILE:-$repo/loadtest/thresholds/kind.json}
mkdir -p "$out"

# k6_parts NAME API PARTS: runs the scenario as PARTS k6 processes and merges their reports. k6's
# own exit code is ignored: merge_summaries.py judges the merged run.
k6_parts() {
  local name=$1 api=$2 parts=$3 i
  rm -f "$out/$name"-part-*.json
  for i in $(seq 1 "$parts"); do
    LOADTEST_URL=$api LOADTEST_TOKEN_FILE=$root/member.token LOADTEST_SEED=$out/seed.json \
      LOADTEST_TENANTS=${CHAOS_TENANTS:-} \
      LOADTEST_THRESHOLDS=$profile LOADTEST_PARTS=$parts LOADTEST_SUMMARY=$out/$name-part-$i.json \
      "$root/bin/k6" run --quiet "$repo/loadtest/k6/$name.js" > "$out/$name-part-$i.log" 2>&1 || true &
  done
  wait
  python3 -I "$repo/loadtest/k6/lib/merge_summaries.py" --thresholds "$profile" "$out/$name"-part-*.json \
    > "$out/$name.json"
}

ledger() {
  python3 -I "$repo/loadtest/chaos/ledger.py" upload --api "$1" --token-file "$root/admin.token" \
    --folder "$2" --ledger "$out/ledger.jsonl" --stats "$out/ledger-stats.json" \
    --stop-file "$out/ledger.stop" > "$out/ledger.log" 2>&1
}

probe() {
  rm -f "$out/probe.jsonl" "$out/probe.stop"
  python3 -I "$repo/loadtest/chaos/probe.py" run --api "$1" --token-file "$root/$2" \
    --out "$out/probe.jsonl" --stop-file "$out/probe.stop" > "$out/probe.log" 2>&1
}

# detached JOB ARGS...: runs the job in a new session (where setsid exists; macOS has none) and
# marks it done whatever its status.
detached() {
  local job=$1 detach=(nohup)
  shift
  command -v setsid > /dev/null && detach=(setsid nohup)
  rm -f "$out/$job.done"
  # shellcheck disable=SC2016 # expanded by the detached shell
  "${detach[@]}" bash -c '"$@"; touch "$0"' "$out/$job.done" bash "$0" run "$job" "$@" > /dev/null 2>&1 &
}

case ${1:-} in
  scenario) k6_parts "$2" "$3" "$4" ;;
  mixed | ledger | probe) detached "$@" ;;
  run)
    shift
    case $1 in
      mixed) k6_parts mixed "$2" "$3" || true ;;
      ledger) ledger "$2" "$3" ;;
      probe) probe "$2" "$3" ;;
    esac
    ;;
  *)
    echo "usage: in_pod.sh scenario NAME API PARTS | mixed API PARTS | ledger API FOLDER | probe API TOKEN" >&2
    exit 64
    ;;
esac
