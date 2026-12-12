#!/usr/bin/env python3
"""The chaos run's verdicts and its report (task 5.3).

    verdict.py budget [--k6 SUMMARY.json] --ledger-stats STATS.json [--limit 0.001] --out B.json
    verdict.py timeline --events EVENTS.jsonl --out T.json
    verdict.py restart --k6 SUMMARY.json --events EVENTS.jsonl --out R.json
    verdict.py audit --results AUDIT.tsv [--expect ORG]... --out A.json
    verdict.py shard-down --k6 SUMMARY.json --probe PROBE.jsonl --down-at T --up-at T --out S.json
    verdict.py move --status MOVE-STATUS.txt --exit-code N [--ledger-stats STATS.json] --out M.json
    verdict.py online-move --status MOVE-STATUS.txt --exit-code N --timeline STEPS.tsv
               [--ledger-stats STATS.json] [--fence-limit 4] [--max-lock-failures 2] --out O.json
    verdict.py replication --objects OBJECTS.tsv --out R.json
    verdict.py subscriber-kill --kill KILL.json --final FINAL.json --out K.json
    verdict.py slot-over-limit --samples SAMPLES.jsonl --final FINAL.json --limits LIMITS.json --out S.json
    verdict.py mover-kill --kills KILLS.jsonl --steps "STEP..." --final FINAL.json --out M.json
    verdict.py report --out REPORT.json NAME=FILE...

- `budget`: failed requests stay within 0.1% of requests. A failure is a 5xx answer or no
  answer at all (a connection the killed pod reset: no proxy stands between the client and the
  pods, so a dropped request never turns into a 5xx). The requests are the k6 mixed scenario's
  (its report, `loadtest/k6/lib/report.js`; k6 does not retry) plus the ledger's. On the k6 side
  the failures are its failed checks (every request checks its status, so a 5xx and a status 0
  both fail one; a download cut mid-body fails a second check, so this errs high), and never
  fewer than its `http_5xx`. On the ledger side they are the final 5xx and network failures; an
  attempt that was retried counts neither as a request nor as a failure, only its last one does.
- `timeline`: every fault the harness injected (one JSON line each, with `ok`) went as planned:
  the target was found, killed or paused, and the cluster recovered in time.
- `restart` (run.sh `restart`, task 1.7): a rolling restart of the API pods under the mixed
  scenario failed no request at all: no 5xx and no failed check (a request a stopping pod drops
  ends as a connection reset, status 0, never as a 5xx, since no proxy stands in between; every
  request checks its status, so it fails a check). The rollout ran and completed while the load
  still ran (the `load-outlasted-rollout` event), and k6 made requests.
- `audit`: `rustdrive admin audit verify` passed for every tenant (`org_id<TAB>exit code` lines);
  no tenant at all is a failure, and so is a tenant named with `--expect` (the organization a
  phase-9 scenario moved) that was not verified.
- `shard-down` (phase 8, shard_down.sh): while shard s1 is down from `--down-at` until it is
  ready again at `--up-at` (Unix seconds; the pod's Ready transition), the s0 tenants' mixed load
  stays within the 0.1% error budget; the s1 organization's probe (probe.py) gets 503
  `shard_unavailable` within 3.5 s of the shard going down, counted from the sending of the first
  probe answered after `--down-at` that did not succeed (the kubectl calls that stop the shard
  take a moment), which must itself be sent within 2 s of `--down-at`; every probe answer from
  `--down-at` on is a 200 or a retryable 503 (`shard_unavailable` or `unavailable`), never a
  denial, a 404, a 500 or no answer (authorization does not fail open), also between the shard's
  return and the first success; and that first success comes within 30 s of the shard being
  ready, with the last probe answer a success.
- `move` (phase 8, move_under_load.sh): `rustdrive admin tenant move` exited 0 and its
  `move-status` reached `cleanup_pending` or `done`; reports the fenced time from the status
  (fence to cut-over) and the fence the ledger's client saw (first to last `tenant_moving`).
- `online-move`, `replication`, `subscriber-kill`, `slot-over-limit`, `mover-kill` (phase 9,
  the online-move scenarios): see verdict_online.py.
- `report`: the named verdicts (each a JSON object with `ok`) in one document, `passed` when all
  passed. It prints a summary and exits 1 when the run failed.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from datetime import datetime
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import verdict_online  # noqa: E402
from common import read_jsonl, write_json  # noqa: E402

DEFAULT_LIMIT = 0.001
# W2-SCALE (phase 8): how soon a down shard's tenants must see it, and how soon they recover.
# A pod's first request to a shard that just died waits out the shard pool's 3 s acquire
# timeout (T23) before the shard fails fast, so the limit is that timeout plus 0.5 s of request
# overhead; a strict 3 s passed or failed depending on which pod answered first.
SHARD_POOL_ACQUIRE_TIMEOUT_S = 3.0
SHARD_DOWN_DETECT_S = SHARD_POOL_ACQUIRE_TIMEOUT_S + 0.5
SHARD_DOWN_RECOVER_S = 30.0
# How long after the kubectl call the first failing probe may be sent: a shard that is slow to
# die must not hide time from the detection limit.
SHARD_DOWN_STOP_S = 2.0
# A down shard's tenants may get these 503s, which are neither a denial nor an allow.
SHARD_DOWN_CODES = ("shard_unavailable", "unavailable")
# The steps of a move that cut over.
MOVED_STEPS = ("cleanup_pending", "done")
NO_LEDGER = {"requests": 0, "retried": 0, "final_5xx": 0, "final_network": 0}


def budget(k6: dict | None, ledger: dict, limit: float) -> dict:
    k6 = k6 or {}
    requests = k6.get("requests", 0) + ledger["requests"] - ledger["retried"]
    k6_failures = max(k6.get("http_5xx", 0), k6.get("checks_failed", 0))
    errors = k6_failures + ledger["final_5xx"] + ledger["final_network"]
    ratio = errors / requests if requests else 0.0
    return {
        "requests": requests,
        "errors": errors,
        "http_5xx": k6.get("http_5xx", 0) + ledger["final_5xx"],
        "k6_failed_checks": k6.get("checks_failed", 0),
        "ledger_network_failures": ledger["final_network"],
        "excluded_retries": ledger["retried"],
        "ratio": round(ratio, 6),
        "limit": limit,
        "ok": requests > 0 and ratio <= limit,
    }


def timeline(events: list[dict]) -> dict:
    return {"events": events, "ok": bool(events) and all(event.get("ok") for event in events)}


def restart(k6: dict | None, events: list[dict]) -> dict:
    k6 = k6 or {}
    requests, http_5xx = k6.get("requests", 0), k6.get("http_5xx", 0)
    failures = max(http_5xx, k6.get("checks_failed", 0))
    rolled = any(str(event.get("fault", "")).startswith("rollout-") for event in events)
    under_load = any(event.get("fault") == "load-outlasted-rollout" for event in events)
    return {
        "requests": requests,
        "http_5xx": http_5xx,
        "failed_checks": k6.get("checks_failed", 0),
        "failures": failures,
        "events": events,
        "ok": requests > 0 and failures == 0 and rolled and under_load and timeline(events)["ok"],
    }


def audit(rows: list[list[str]], expected: list[str] | None = None) -> dict:
    tenants = {row[0]: len(row) > 1 and row[1] == "0" for row in rows if row and row[0]}
    failed = sorted(tenant for tenant, passed in tenants.items() if not passed)
    missing = sorted(set(expected or []) - set(tenants))
    return {
        "tenants": len(tenants),
        "failed": failed,
        "missing": missing,
        "ok": bool(tenants) and not failed and not missing,
    }


def first_at(rows: list[dict], since: float, match) -> float | None:
    """Seconds from `since` to the first answer at or after it that `match`es."""
    for row in rows:
        if row["answered"] >= since and match(row):
            return round(row["answered"] - since, 3)
    return None


def unavailable(row: dict) -> bool:
    return row["status"] == 503 and row.get("code") in SHARD_DOWN_CODES


def stopped_at(rows: list[dict], down_at: float) -> float:
    """When the shard stopped serving: the sending of the first probe answered after `down_at`
    that did not succeed (the kubectl calls that stop it take a moment), never before `down_at`;
    `down_at` when every probe succeeded."""
    failing = (row["sent"] for row in rows if row["answered"] >= down_at and row["status"] != 200)
    return max(next(failing, down_at), down_at)


def shard_down(k6: dict | None, rows: list[dict], down_at: float, up_at: float, limit: float) -> dict:
    s0 = budget(k6, NO_LEDGER, limit)
    stopped = stopped_at(rows, down_at)
    detected = first_at(rows, stopped, lambda row: unavailable(row) and row.get("code") == "shard_unavailable")
    recovered = first_at(rows, up_at, lambda row: row["status"] == 200)
    # Answered once the shard went down: a 200 may come before the nodes notice and after it
    # is back; anything else, a hang included, must be a retryable 503.
    wrong = [
        row for row in rows
        if row["answered"] >= down_at and row["status"] != 200 and not unavailable(row)
    ]
    checks = {
        "s0_budget": s0["ok"],
        "stopped_promptly": stopped - down_at <= SHARD_DOWN_STOP_S,
        "detected": detected is not None and detected <= SHARD_DOWN_DETECT_S,
        "only_retryable_503s": not wrong,
        "recovered": recovered is not None and recovered <= SHARD_DOWN_RECOVER_S,
        "ends_recovered": bool(rows) and rows[-1]["status"] == 200,
    }
    return {
        "s0": s0,
        "probes": len(rows),
        "stopped_after_s": round(stopped - down_at, 3),
        "stop_limit_s": SHARD_DOWN_STOP_S,
        "detected_s": detected,
        "detect_limit_s": SHARD_DOWN_DETECT_S,
        "recovered_s": recovered,
        "recover_limit_s": SHARD_DOWN_RECOVER_S,
        "down_s": round(up_at - down_at, 3),
        "unexpected": wrong[:20],
        "unexpected_count": len(wrong),
        "checks": checks,
        "ok": all(checks.values()),
    }


# `2026-12-09 23:52:06.9551 +00:00:00`: how `move-status` prints a time; the hour is not
# zero-padded (`2026-12-11 5:07:35.023545 +00:00:00`).
STATUS_TIME = re.compile(r"(\d{4}-\d\d-\d\d) (\d{1,2})(:\d\d:\d\d)(?:\.(\d+))? ([+-]\d\d):(\d\d)(?::\d\d)?")


def status_time(text: str) -> datetime | None:
    found = STATUS_TIME.search(text)
    if not found:
        return None
    day, hour, rest, fraction, hours, minutes = found.groups()
    micros = (fraction or "0")[:6].ljust(6, "0")
    return datetime.fromisoformat(f"{day}T{hour.zfill(2)}{rest}.{micros}{hours}:{minutes}")


def move(status: str, exit_code: int, ledger: dict | None) -> dict:
    step = re.search(r"^step: (\S+)", status, re.MULTILINE)
    fence = re.search(r"^fenced at: (.+) \(until (.+) or later\)", status, re.MULTILINE)
    fenced_s = None
    if fence:
        start, end = status_time(fence.group(1)), status_time(fence.group(2))
        if start and end:
            fenced_s = round((end - start).total_seconds(), 3)
    ledger = ledger or {}
    first, last = ledger.get("fenced_first"), ledger.get("fenced_last")
    step_name = step.group(1) if step else None
    return {
        "step": step_name,
        "exit_code": exit_code,
        "fenced_s": fenced_s,
        "client_fenced_s": round(last - first, 3) if first and last else None,
        "fenced_answers": ledger.get("fenced", 0),
        "ok": exit_code == 0 and step_name in MOVED_STEPS and fenced_s is not None,
    }


def report(parts: dict[str, dict]) -> dict:
    return {"checks": parts, "passed": bool(parts) and all(part.get("ok") for part in parts.values())}


def render(document: dict) -> str:
    lines = [f"chaos run: {'PASSED' if document['passed'] else 'FAILED'}"]
    for name, part in sorted(document["checks"].items()):
        lines.append(f"  {'ok  ' if part.get('ok') else 'FAIL'} {name}")
    return "\n".join(lines) + "\n"


def read_json(path: str | None):
    if not path:
        return None
    return json.loads(Path(path).read_text())


def read_parts(pairs: list[str]) -> dict[str, dict]:
    """NAME=FILE pairs; a missing or unreadable file is a failed part, never a skipped one."""
    parts = {}
    for pair in pairs:
        name, _, path = pair.partition("=")
        try:
            parts[name] = json.loads(Path(path).read_text())
        except (OSError, ValueError) as error:
            parts[name] = {"ok": False, "error": f"no verdict: {error}"}
    return parts


def parse_args(argv):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    spending = commands.add_parser("budget")
    spending.add_argument("--k6")
    spending.add_argument("--ledger-stats", required=True)
    spending.add_argument("--limit", type=float, default=DEFAULT_LIMIT)
    events = commands.add_parser("timeline")
    events.add_argument("--events", required=True)
    rolling = commands.add_parser("restart")
    rolling.add_argument("--k6")
    rolling.add_argument("--events", required=True)
    chain = commands.add_parser("audit")
    chain.add_argument("--results", required=True)
    chain.add_argument("--expect", action="append", default=[])
    down = commands.add_parser("shard-down")
    down.add_argument("--k6")
    down.add_argument("--probe", required=True)
    down.add_argument("--down-at", type=float, required=True)
    down.add_argument("--up-at", type=float, required=True)
    down.add_argument("--limit", type=float, default=DEFAULT_LIMIT)
    moved = commands.add_parser("move")
    moved.add_argument("--status", required=True)
    moved.add_argument("--exit-code", type=int, required=True)
    moved.add_argument("--ledger-stats")
    add_online_commands(commands)
    summary = commands.add_parser("report")
    summary.add_argument("parts", nargs="+")
    for command in commands.choices.values():
        command.add_argument("--out", default="-")
    return parser.parse_args(argv)


def add_online_commands(commands) -> None:
    """The phase-9 subcommands (verdict_online.py)."""
    online = commands.add_parser("online-move")
    online.add_argument("--status", required=True)
    online.add_argument("--exit-code", type=int, required=True)
    online.add_argument("--timeline", required=True)
    online.add_argument("--ledger-stats")
    online.add_argument("--fence-limit", type=float, default=verdict_online.KIND_FENCE_LIMIT_S)
    online.add_argument("--max-lock-failures", type=int, default=verdict_online.MAX_LOCK_FAILURES)
    objects = commands.add_parser("replication")
    objects.add_argument("--objects", required=True)
    subscriber = commands.add_parser("subscriber-kill")
    subscriber.add_argument("--kill", required=True)
    subscriber.add_argument("--final", required=True)
    slot = commands.add_parser("slot-over-limit")
    slot.add_argument("--samples", required=True)
    slot.add_argument("--final", required=True)
    slot.add_argument("--limits", required=True)
    kills = commands.add_parser("mover-kill")
    kills.add_argument("--kills", required=True)
    kills.add_argument("--steps", required=True)
    kills.add_argument("--final", required=True)


def text_of(path: str) -> str:
    """The file's text, or nothing when it is missing (a missing input fails its verdict)."""
    return Path(path).read_text() if Path(path).exists() else ""


def json_or_empty(path: str) -> dict:
    try:
        return json.loads(Path(path).read_text())
    except (OSError, ValueError):
        return {}


def online_verdict_for(args) -> dict:
    if args.command == "online-move":
        rows = verdict_online.parse_timeline(text_of(args.timeline).splitlines())
        return verdict_online.online_move(
            text_of(args.status),
            args.exit_code,
            rows,
            read_json(args.ledger_stats),
            args.fence_limit,
            args.max_lock_failures,
        )
    if args.command == "replication":
        rows = [line.split("\t") for line in text_of(args.objects).splitlines() if line.strip()]
        return verdict_online.replication(rows)
    if args.command == "subscriber-kill":
        return verdict_online.subscriber_kill(json_or_empty(args.kill), json_or_empty(args.final))
    if args.command == "slot-over-limit":
        samples = read_jsonl(args.samples) if Path(args.samples).exists() else []
        return verdict_online.slot_over_limit(samples, json_or_empty(args.final), json_or_empty(args.limits))
    kills = read_jsonl(args.kills) if Path(args.kills).exists() else []
    return verdict_online.mover_kill(kills, args.steps.split(), json_or_empty(args.final))


ONLINE_COMMANDS = ("online-move", "replication", "subscriber-kill", "slot-over-limit", "mover-kill")


def verdict_for(args) -> dict:
    if args.command in ONLINE_COMMANDS:
        return online_verdict_for(args)
    if args.command == "budget":
        return budget(read_json(args.k6), read_json(args.ledger_stats), args.limit)
    if args.command in ("timeline", "restart"):
        events = read_jsonl(args.events) if Path(args.events).exists() else []
        return timeline(events) if args.command == "timeline" else restart(read_json(args.k6), events)
    if args.command == "audit":
        rows = [line.split("\t") for line in Path(args.results).read_text().splitlines()]
        return audit(rows, args.expect)
    if args.command == "shard-down":
        rows = read_jsonl(args.probe) if Path(args.probe).exists() else []
        return shard_down(read_json(args.k6), rows, args.down_at, args.up_at, args.limit)
    if args.command == "move":
        status = Path(args.status).read_text() if Path(args.status).exists() else ""
        return move(status, args.exit_code, read_json(args.ledger_stats))
    return report(read_parts(args.parts))


def main(argv=None) -> int:
    args = parse_args(argv)
    result = verdict_for(args)
    write_json(args.out, result)
    if args.command == "report":
        print(render(result), end="")
        return 0 if result["passed"] else 1
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
