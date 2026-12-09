#!/usr/bin/env python3
"""The chaos run's verdicts and its report (task 5.3).

    verdict.py budget [--k6 SUMMARY.json] --ledger-stats STATS.json [--limit 0.001] --out B.json
    verdict.py timeline --events EVENTS.jsonl --out T.json
    verdict.py restart --k6 SUMMARY.json --events EVENTS.jsonl --out R.json
    verdict.py audit --results AUDIT.tsv --out A.json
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
  no tenant at all is a failure.
- `report`: the named verdicts (each a JSON object with `ok`) in one document, `passed` when all
  passed. It prints a summary and exits 1 when the run failed.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from common import read_jsonl, write_json  # noqa: E402

DEFAULT_LIMIT = 0.001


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


def audit(rows: list[list[str]]) -> dict:
    tenants = {row[0]: row[1] == "0" for row in rows if row and row[0]}
    failed = sorted(tenant for tenant, passed in tenants.items() if not passed)
    return {"tenants": len(tenants), "failed": failed, "ok": bool(tenants) and not failed}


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
    summary = commands.add_parser("report")
    summary.add_argument("parts", nargs="+")
    for command in commands.choices.values():
        command.add_argument("--out", default="-")
    return parser.parse_args(argv)


def verdict_for(args) -> dict:
    if args.command == "budget":
        return budget(read_json(args.k6), read_json(args.ledger_stats), args.limit)
    if args.command in ("timeline", "restart"):
        events = read_jsonl(args.events) if Path(args.events).exists() else []
        return timeline(events) if args.command == "timeline" else restart(read_json(args.k6), events)
    if args.command == "audit":
        rows = [line.split("\t") for line in Path(args.results).read_text().splitlines()]
        return audit(rows)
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
