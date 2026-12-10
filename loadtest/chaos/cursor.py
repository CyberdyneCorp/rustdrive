#!/usr/bin/env python3
"""Change-feed cursor continuity across a tenant move (phase 9, online_move_under_load.sh).

    cursor.py start --api URL --token-file F --out C.json
    cursor.py check --api URL --token-file F --cursor C.json --ledger L.jsonl --out X.json

`start` saves a start cursor (`GET /v1/changes/start-cursor`), taken before the move and the
ledger's first upload. `check`, after the move, pages `GET /v1/changes` from that cursor until
the feed is up to date (a 503 is retried) and passes when the cursor handed out before the move
still works after it (no 400 or 410) and every upload of the ledger appears exactly once as a
`file.created` change: events keep their numbers when they move, so a cursor continues right
after its position and sees every change once (docs/api/changes.md, "Tenant moves").
"""

from __future__ import annotations

import argparse
import json
import sys
import time
from collections import Counter
from pathlib import Path
from urllib.parse import quote

sys.path.insert(0, str(Path(__file__).resolve().parent))

from common import Api, read_jsonl, read_token, with_retries, write_json  # noqa: E402

PAGE_SIZE = 1000
# A page may be short or empty with `upToDate: false`; the feed is finite, so this only stops a
# server that never says it is up to date.
MAX_PAGES = 10_000
ATTEMPTS = 8
PAUSE_S = 1.0


def start_cursor(api: Api) -> str:
    answers = with_retries(lambda: api.request("GET", "/v1/changes/start-cursor"), ATTEMPTS, PAUSE_S)
    if answers[-1].status != 200:
        raise SystemExit(f"GET /v1/changes/start-cursor answered {answers[-1].status}")
    return answers[-1].json()["cursor"]


def read_feed(api: Api, cursor: str, sleep=time.sleep) -> tuple[list[dict], int | None, int]:
    """Every change after `cursor`: the changes, the failing status (None when the feed was read
    to its end) and the pages read."""
    changes: list[dict] = []
    for page in range(1, MAX_PAGES + 1):
        path = f"/v1/changes?cursor={quote(cursor, safe='')}&pageSize={PAGE_SIZE}"
        answer = with_retries(lambda: api.request("GET", path), ATTEMPTS, PAUSE_S, sleep)[-1]
        if answer.status != 200:
            return changes, answer.status, page
        body = answer.json()
        changes.extend(body.get("changes", []))
        cursor = body["nextCursor"]
        if body.get("upToDate"):
            return changes, None, page
    return changes, -1, MAX_PAGES


def continuity(changes: list[dict], uploads: list[str], failure: int | None, pages: int) -> dict:
    """The ledger's uploads among the changes read from the cursor."""
    created = Counter(c.get("fileId") for c in changes if c.get("kind") == "file.created")
    missing = [file_id for file_id in uploads if created[file_id] == 0]
    repeated = [file_id for file_id in uploads if created[file_id] > 1]
    return {
        "changes": len(changes),
        "pages": pages,
        "uploads": len(uploads),
        "failure_status": failure,
        "missing": missing[:20],
        "missing_count": len(missing),
        "repeated": repeated[:20],
        "repeated_count": len(repeated),
        # No upload proves nothing.
        "ok": failure is None and bool(uploads) and not missing and not repeated,
    }


def parse_args(argv):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("start", "check"):
        command = commands.add_parser(name)
        command.add_argument("--api", action="append", required=True)
        command.add_argument("--token-file", required=True)
        command.add_argument("--out", default="-")
    check = commands.choices["check"]
    check.add_argument("--cursor", required=True)
    check.add_argument("--ledger", required=True)
    return parser.parse_args(argv)


def main(argv=None) -> int:
    args = parse_args(argv)
    api = Api(args.api, read_token(args.token_file))
    if args.command == "start":
        write_json(args.out, {"cursor": start_cursor(api), "at": time.time()})
        return 0
    cursor = json.loads(Path(args.cursor).read_text())["cursor"]
    uploads = [entry["fileId"] for entry in read_jsonl(args.ledger)]
    changes, failure, pages = read_feed(api, cursor)
    result = continuity(changes, uploads, failure, pages)
    write_json(args.out, result)
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
