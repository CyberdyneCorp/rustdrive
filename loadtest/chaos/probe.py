#!/usr/bin/env python3
"""Probe one organization's API answers over time (phase 8, the shard_down scenario).

    probe.py run --api URL --token-file F --out P.jsonl --stop-file STOP [--interval-ms 250]

Sends `GET /v1/drives` (a read on the organization's shard) every interval until STOP exists,
and appends one JSON line per request: when it was sent and answered (Unix seconds), its status
(0 when no answer arrived) and the problem's `code`, if any. verdict.py `shard_down` reads the
lines against the times the shard went down and came back.
"""

from __future__ import annotations

import argparse
import json
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from common import Api, Response, read_token  # noqa: E402

TIMEOUT_S = 10.0


def problem_code(answer: Response) -> str | None:
    """The `code` of a problem answer, or None."""
    if answer.status < 400 or not answer.body:
        return None
    try:
        code = answer.json().get("code")
    except (ValueError, AttributeError):
        return None
    return code if isinstance(code, str) else None


def sample(api: Api, clock=time.time) -> dict:
    sent = clock()
    answer = api.request("GET", "/v1/drives")
    return {"sent": sent, "answered": clock(), "status": answer.status, "code": problem_code(answer)}


def run(api: Api, out: Path, stop, interval_s: float, sleep=time.sleep, clock=time.time) -> int:
    """Samples until `stop()`; returns how many lines it wrote."""
    written = 0
    with out.open("a", encoding="utf-8") as lines:
        while not stop():
            lines.write(json.dumps(sample(api, clock)) + "\n")
            lines.flush()
            written += 1
            sleep(interval_s)
    return written


def parse_args(argv):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    probe = commands.add_parser("run")
    probe.add_argument("--api", action="append", required=True)
    probe.add_argument("--token-file", required=True)
    probe.add_argument("--out", required=True)
    probe.add_argument("--stop-file", required=True)
    probe.add_argument("--interval-ms", type=int, default=250)
    return parser.parse_args(argv)


def main(argv=None) -> int:
    args = parse_args(argv)
    api = Api(args.api, read_token(args.token_file), timeout=TIMEOUT_S)
    run(api, Path(args.out), lambda: Path(args.stop_file).exists(), args.interval_ms / 1000)
    return 0


if __name__ == "__main__":
    sys.exit(main())
