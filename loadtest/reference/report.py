#!/usr/bin/env python3
"""The reference-cluster run's report (phase 7, tasks 6.1 and 6.2; loadtest/reference/run.sh).

    report.py node-rates --before DIR --after DIR --seconds N --out RATES.json
    report.py holders --samples SAMPLES.jsonl [--task audit.writer] [--limit 30] --out H.json
    report.py summary --dir OUT [--profile reference.json] --out REPORT.json

- `node-rates`: per API pod, the plaintext download rate over the download scenario, from
  `rustdrive_download_bytes_total` (every interface) scraped before and after it (one
  `<pod>.prom` file per pod in each directory). Decision S12: the per-node throughput the
  ROADMAP security note asks for. A pod missing from either scrape (restarted meanwhile) is
  listed without a rate.
- `holders`: from samples of `rustdrive_singleton_held{task}` on every worker (one JSON line per
  sample: `{"at": seconds, "held": {"<pod>": 0 or 1}}`), whether the task never had two holders
  and every gap without a holder was shorter than `--limit` seconds (decision S3: takeover within
  30 s). A gap is measured from the last sample with a holder to the first one with a holder again,
  and from the first sample to the first holder and from the last holder to the last sample. A
  sample in which no worker could be scraped is missing data and fails the verdict, as does a run
  in which no sample shows a holder.
- `summary`: the targets of `thresholds/reference.json` against the run's files in OUT (listing
  and download reports of `loadtest/chaos/run.sh scenario`, `resumable.json`,
  `chaos-report.json`, `holders.json`, `playwright.json`, and the node partition: the operator's
  `partition.txt` or a passed `partition` fault in `timeline.jsonl`), one verdict each, `passed`
  when all passed. A missing file fails its check: a run without the web suite or the partition
  is not a gate pass. Prints a summary and exits 1 when the run failed.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

DOWNLOAD_SERIES = "rustdrive_download_bytes_total"
HELD_SERIES = "rustdrive_singleton_held"
MB = 1_000_000
# The ROADMAP's 5 GB resumable upload (tests/resumable_5gb.rs uploads 5 GiB by default).
RESUMABLE_BYTES = 5 * 2**30


def downloaded_bytes(text: str) -> float:
    """The sum of every `rustdrive_download_bytes_total` series of one scrape."""
    total = 0.0
    for line in text.splitlines():
        if line.startswith(DOWNLOAD_SERIES + "{") or line.startswith(DOWNLOAD_SERIES + " "):
            total += float(line.rsplit(" ", 1)[1])
    return total


def scrapes(directory: Path) -> dict[str, float]:
    return {path.stem: downloaded_bytes(path.read_text()) for path in sorted(directory.glob("*.prom"))}


def node_rates(before: dict[str, float], after: dict[str, float], seconds: float) -> dict:
    nodes = {}
    for pod in sorted(set(before) | set(after)):
        if pod in before and pod in after and seconds > 0:
            nodes[pod] = {"mb_per_s": round((after[pod] - before[pod]) / seconds / MB, 3)}
        else:
            nodes[pod] = {"mb_per_s": None, "note": "not scraped both before and after"}
    known = [n["mb_per_s"] for n in nodes.values() if n["mb_per_s"] is not None]
    return {"seconds": seconds, "nodes": nodes, "aggregate_mb_per_s": round(sum(known), 3)}


def holders(samples: list[dict], limit: float) -> dict:
    """Fails closed: no samples, a sample in which no worker could be scraped (an empty `held`),
    a run without any holder, two holders at once, or a gap without a holder (counted from the
    first sample and up to the last one too) of `limit` seconds or more."""
    ordered = sorted(samples, key=lambda s: s["at"])
    counts = [(s["at"], sum(s["held"].values())) for s in ordered]
    most = max((count for _, count in counts), default=0)
    unscraped = sum(1 for s in ordered if not s["held"])
    edges = [ordered[0]["at"], *(at for at, count in counts if count), ordered[-1]["at"]] if ordered else []
    longest = max((later - earlier for earlier, later in zip(edges, edges[1:])), default=0.0)
    return {
        "samples": len(samples),
        "unscraped_samples": unscraped,
        "most_holders": most,
        "longest_gap_s": round(longest, 1),
        "limit_s": limit,
        "ok": bool(samples) and unscraped == 0 and most == 1 and longest < limit,
    }


def target(name: str, value, limit, ok: bool) -> dict:
    return {"name": name, "value": value, "limit": limit, "ok": ok}


def read(path: Path) -> dict | None:
    try:
        return json.loads(path.read_text())
    except (OSError, ValueError):
        return None


def partitioned(out: Path) -> bool:
    """Whether the run partitioned a node: the operator's non-empty `partition.txt` (real
    hardware), or a passed `partition` fault in the chaos timeline (kind's `docker pause`)."""
    record = out / "partition.txt"
    if record.is_file() and record.read_text().strip():
        return True
    try:
        lines = (out / "timeline.jsonl").read_text().splitlines()
        events = [json.loads(line) for line in lines if line.strip()]
    except (OSError, ValueError):
        return False
    return any(event.get("fault") == "partition" and event.get("ok") is True for event in events)


def summary(out: Path, profile: dict) -> dict:
    limits = profile["thresholds"]
    listing = read(out / "listing.json") or {}
    download = read(out / "download.json") or {}
    resumable = read(out / "resumable.json") or {}
    chaos = read(out / "chaos-report.json") or {}
    held = read(out / "holders.json") or {}
    p99, p99_limit = listing.get("listing_p99_ms"), limits["listing_p99_ms"]
    rate, rate_limit = download.get("download_mb_per_s"), limits["download_mb_per_s"]
    size = resumable.get("bytes") or 0
    checks = {
        "listing_p99": target("p99 folder listing (ms)", p99, p99_limit,
                              listing.get("passed") is True and p99 is not None and p99 < p99_limit),
        "download": target("aggregate download (MB/s)", rate, rate_limit,
                           download.get("passed") is True and rate is not None and rate >= rate_limit),
        "resumable": target("resumable upload across a restart (bytes)", size, RESUMABLE_BYTES,
                            resumable.get("ok") is True and size >= RESUMABLE_BYTES),
        "chaos": target("chaos run", chaos.get("passed"), True, chaos.get("passed") is True),
        "holders": target("most audit.writer holders", held.get("most_holders"), 1, held.get("ok") is True),
    }
    web = read(out / "playwright.json") or {}
    checks["web"] = target("Playwright stack suite", web.get("ok"), True, web.get("ok") is True)
    partition = partitioned(out)
    checks["partition"] = target("node partition recorded", partition, True, partition)
    return {"profile": profile["name"], "checks": checks, "passed": all(c["ok"] for c in checks.values())}


def render(report: dict) -> str:
    lines = [f"reference run: {'PASSED' if report['passed'] else 'FAILED'}"]
    for check in report["checks"].values():
        lines.append(f"  {'ok  ' if check['ok'] else 'FAIL'} {check['name']}: {check['value']} (limit {check['limit']})")
    return "\n".join(lines) + "\n"


def parse_args(argv):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    rates = commands.add_parser("node-rates")
    rates.add_argument("--before", type=Path, required=True)
    rates.add_argument("--after", type=Path, required=True)
    rates.add_argument("--seconds", type=float, required=True)
    held = commands.add_parser("holders")
    held.add_argument("--samples", type=Path, required=True)
    held.add_argument("--limit", type=float, default=30.0)
    whole = commands.add_parser("summary")
    whole.add_argument("--dir", type=Path, required=True)
    whole.add_argument("--profile", type=Path, default=Path(__file__).resolve().parent.parent / "thresholds" / "reference.json")
    for command in commands.choices.values():
        command.add_argument("--out", type=Path, required=True)
    return parser.parse_args(argv)


def run(args) -> tuple[dict, bool]:
    if args.command == "node-rates":
        result = node_rates(scrapes(args.before), scrapes(args.after), args.seconds)
        return result, True
    if args.command == "holders":
        lines = args.samples.read_text().splitlines() if args.samples.exists() else []
        result = holders([json.loads(line) for line in lines if line.strip()], args.limit)
        return result, result["ok"]
    result = summary(args.dir, json.loads(args.profile.read_text()))
    sys.stdout.write(render(result))
    return result, result["passed"]


def main(argv=None) -> int:
    args = parse_args(argv)
    result, ok = run(args)
    args.out.write_text(json.dumps(result, indent=2, sort_keys=True) + "\n")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
