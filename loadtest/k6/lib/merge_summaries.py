#!/usr/bin/env python3
"""Merge the summary.json reports of several k6 processes that ran one scenario at once.

Download throughput is client-bound in small clusters, so the kind Job runs k6 in several pods
(`parallelism`, each with LOADTEST_PARTS set to the pod count) and this script adds up their
reports. It applies the rules of report.js to the totals:

- counts (requests, 5xx, failed checks, listing pages, downloaded bytes, uploads) are summed;
- the duration is the longest run, and the aggregate download rate is the summed bytes over it;
- the listing p99 is the highest per-process p99: percentiles do not add up, so the merged
  run passes only when every process's p99 met the limit.

    merge_summaries.py --thresholds loadtest/thresholds/kind.json pod-*/summary.json \
        > summary.json

Prints the merged report as JSON and exits 1 when a target fails, 2 on unusable input.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

MB = 1e6
SUMMED = (
    "requests",
    "http_5xx",
    "checks_failed",
    "listing_pages",
    "download_bytes",
    "uploads",
)
# Target → (report value, comparison), as TARGETS in report.js.
TARGETS = {
    "listing_p99_ms": ("listing_p99_ms", "below"),
    "download_mb_per_s": ("download_mb_per_s", "at_least"),
    "max_5xx": ("http_5xx", "at_most"),
    "max_failed_checks": ("checks_failed", "at_most"),
}


class MergeError(Exception):
    """The reports cannot be merged."""


def passes(target: str, value: float | None, limit: float) -> bool:
    if value is None:
        return False
    rule = TARGETS[target][1]
    if rule == "below":
        return value < limit
    if rule == "at_least":
        return value >= limit
    return value <= limit


def highest(values: list[float | None]) -> float | None:
    known = [v for v in values if v is not None]
    return max(known) if known else None


def merge(reports: list[dict], profile: dict) -> dict:
    if not reports:
        raise MergeError("no reports to merge")
    scenarios = {r["scenario"] for r in reports}
    if len(scenarios) != 1:
        raise MergeError(f"reports of different scenarios: {sorted(scenarios)}")
    duration = max(r["duration_s"] for r in reports)
    merged = {
        "scenario": scenarios.pop(),
        "profile": profile["name"],
        "parts": len(reports),
        "duration_s": duration,
    }
    for key in SUMMED:
        merged[key] = sum(r.get(key, 0) for r in reports)
    merged["listing_p99_ms"] = highest([r.get("listing_p99_ms") for r in reports])
    rate = merged["download_bytes"] / MB / duration if duration > 0 else 0
    merged["download_mb_per_s"] = round(rate, 3)

    checked = sorted({t for r in reports for t in r["thresholds"]}, key=list(TARGETS).index)
    limits = profile["thresholds"]
    merged["thresholds"] = {
        target: {
            "limit": limits[target],
            "value": merged[TARGETS[target][0]],
            "ok": passes(target, merged[TARGETS[target][0]], limits[target]),
        }
        for target in checked
    }
    merged["passed"] = all(t["ok"] for t in merged["thresholds"].values())
    return merged


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--thresholds", required=True, type=Path, help="thresholds file")
    parser.add_argument("reports", nargs="+", type=Path, help="summary.json of each process")
    args = parser.parse_args(argv)
    try:
        profile = json.loads(args.thresholds.read_text())
        reports = [json.loads(path.read_text()) for path in args.reports]
        merged = merge(reports, profile)
    except (OSError, ValueError, KeyError, MergeError) as error:
        print(f"merge_summaries: {error}", file=sys.stderr)
        return 2
    json.dump(merged, sys.stdout, indent=2)
    sys.stdout.write("\n")
    return 0 if merged["passed"] else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
