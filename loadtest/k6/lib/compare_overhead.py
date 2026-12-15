#!/usr/bin/env python3
"""Compare the upload latency of runs with quotas on and off (quotas task 3.9).

    compare_overhead.py --limit-percent 10 --out report.json --off off-*.json --on on-*.json

Each input is a report of loadtest/k6/quota_uploads.js. The overhead is how much the median of
the "on" runs' p95 is above that of the "off" runs: a median of several runs, because one run's
p95 on a shared machine moves more than quotas do. Writes and prints the comparison; exits 1
when the overhead is over the limit or a run did not pass its own targets, 2 on unusable input.
"""

from __future__ import annotations

import argparse
import json
import statistics
import sys
from pathlib import Path


class CompareError(Exception):
    """The reports cannot be compared."""


def p95(report: dict, name: str) -> float:
    value = report.get("upload_p95_ms")
    if not isinstance(value, (int, float)) or value <= 0:
        raise CompareError(f"{name} has no upload_p95_ms")
    return value


def load(paths: list[Path]) -> list[dict]:
    runs = []
    for path in paths:
        try:
            report = json.loads(path.read_text())
        except (OSError, ValueError) as err:
            raise CompareError(f"{path}: {err}") from err
        runs.append(
            {
                "run": path.name,
                "upload_p95_ms": p95(report, path.name),
                "uploads": report.get("uploads", 0),
                "passed": report.get("passed") is True,
            }
        )
    return runs


def compare(off: list[dict], on: list[dict], limit_percent: float) -> dict:
    if len(off) != len(on):
        raise CompareError(f"{len(off)} runs off, {len(on)} on")
    medians = [statistics.median(r["upload_p95_ms"] for r in runs) for runs in (off, on)]
    overhead = round((medians[1] / medians[0] - 1) * 100, 2)
    return {
        "off_p95_ms": medians[0],
        "on_p95_ms": medians[1],
        "overhead_percent": overhead,
        "limit_percent": limit_percent,
        "failed_runs": [r["run"] for r in off + on if not r["passed"]],
        "passed": overhead <= limit_percent and all(r["passed"] for r in off + on),
        "off": off,
        "on": on,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--limit-percent", type=float, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--off", type=Path, nargs="+", required=True)
    parser.add_argument("--on", type=Path, nargs="+", required=True)
    args = parser.parse_args(argv)
    try:
        report = compare(load(args.off), load(args.on), args.limit_percent)
    except CompareError as err:
        print(f"compare_overhead: {err}", file=sys.stderr)
        return 2
    text = json.dumps(report, indent=2)
    args.out.write_text(f"{text}\n")
    print(text)
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
