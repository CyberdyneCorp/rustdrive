#!/usr/bin/env python3
"""The client-side ledger of uploads (task 5.3): what the server acknowledged must still be there.

    ledger.py prepare --api URL --token-file F --name chaos-<run>    # prints the new folder's ID
    ledger.py upload  --api URL [--api URL...] --token-file F --folder ID --ledger L.jsonl \
                      --stats S.json --stop-file STOP [--size-kib 64] [--pause-ms 200]
    ledger.py verify  --api URL --token-file F --ledger L.jsonl --out V.json

`upload` sends simple uploads of fresh random content until STOP exists. An upload the server
answered with 201 is appended to the ledger (file ID, size, SHA-256) at once. A request that got
no answer or a 5xx is retried under a new name (a lost answer may hide a committed upload, and a
second upload of the same name would be a 409); retried attempts are counted apart, so the
5xx budget excludes them (verdict.py). A 503 `tenant_moving` (a tenant move fences the
organization's writes, phase 8) is retried too, every FENCE_PAUSE_S for up to FENCE_WAIT_S,
without using up the attempts: it is counted as retried and as `fenced`, with the times of the
first and last fenced answer, the fence as the client saw it, and `fenced_window_max`, the
longest time from one upload's first fenced answer to its first answer that was not fenced
(phase 9's per-fence bound; transient retries after the fence do not count). `verify` downloads every ledger entry and compares its
SHA-256: an acknowledged upload that is gone or different is a lost upload.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import sys
import time
import uuid
from dataclasses import asdict, dataclass
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from common import Api, Response, read_jsonl, read_token, with_retries, write_json  # noqa: E402

UPLOAD_ATTEMPTS = 6
DOWNLOAD_ATTEMPTS = 8
RETRY_PAUSE_S = 1.0
# Past `move.max_fenced_seconds` (300 s by default) a move aborts and unfences the tenant.
FENCE_WAIT_S = 330.0
# Short enough for the per-upload fenced window to bound an online move's fence (verdict_online.py
# LEDGER_FENCE_PAUSE_S).
FENCE_PAUSE_S = 0.5


@dataclass
class Stats:
    """Request counts of an upload run. `retried` attempts are excluded from the 5xx budget."""

    requests: int = 0
    retried: int = 0
    acknowledged: int = 0
    final_5xx: int = 0
    final_network: int = 0
    final_other: int = 0
    fenced: int = 0
    fenced_first: float | None = None
    fenced_last: float | None = None
    fenced_window_max: float = 0.0

    def record(
        self,
        answers: list[Response],
        fenced_at: list[float] | None = None,
        fence_ended_at: float | None = None,
    ) -> None:
        self.requests += len(answers)
        self.retried += len(answers) - 1
        if fenced_at:
            self.fenced += len(fenced_at)
            self.fenced_first = self.fenced_first or fenced_at[0]
            self.fenced_last = fenced_at[-1]
            window = (fence_ended_at or fenced_at[-1]) - fenced_at[0]
            self.fenced_window_max = max(self.fenced_window_max, round(window, 3))
        last = answers[-1].status
        if last == 201:
            self.acknowledged += 1
        elif last >= 500:
            self.final_5xx += 1
        elif last == 0:
            self.final_network += 1
        else:
            self.final_other += 1


def upload_path(folder: str, name: str) -> str:
    return f"/v1/files?uploadType=media&parentId={folder}&name={name}"


def fenced(answer: Response) -> bool:
    """A 503 `tenant_moving`: the write did nothing and may be sent again."""
    if answer.status != 503:
        return False
    try:
        return answer.json().get("code") == "tenant_moving"
    except ValueError:
        return False


@dataclass
class Upload:
    """The answers of one upload's attempts, the last attempt's name, when each fenced answer
    arrived, and when the first answer after them that was not fenced arrived (None when the
    upload was never fenced or gave up fenced)."""

    answers: list[Response]
    name: str
    fenced_at: list[float]
    fence_ended_at: float | None = None


def upload_one(api: Api, folder: str, base: str, body: bytes, sleep=time.sleep, clock=time.time) -> Upload:
    """Uploads `body` with retries, each attempt under its own name: up to UPLOAD_ATTEMPTS
    attempts for transient failures, and fenced answers retried until FENCE_WAIT_S."""
    names: list[str] = []
    fenced_at: list[float] = []

    def attempt() -> Response:
        names.append(f"{base}-a{len(names) + 1}.bin")
        return api.request("POST", upload_path(folder, names[-1]), body, "application/octet-stream")

    answers: list[Response] = []
    failures = 0
    ended = None
    while True:
        answers.append(attempt())
        if fenced(answers[-1]):
            fenced_at.append(clock())
            if fenced_at[-1] - fenced_at[0] >= FENCE_WAIT_S:
                break
            sleep(FENCE_PAUSE_S)
            continue
        if fenced_at and ended is None:
            ended = clock()
        if not answers[-1].transient:
            break
        failures += 1
        if failures >= UPLOAD_ATTEMPTS:
            break
        sleep(RETRY_PAUSE_S * failures)
    if fenced(answers[-1]):
        ended = None
    return Upload(answers, names[-1], fenced_at, ended)


def ledger_entry(answer: Response, name: str, body: bytes) -> dict:
    created = answer.json()
    return {
        "fileId": created["id"],
        "name": name,
        "size": len(body),
        "sha256": hashlib.sha256(body).hexdigest(),
        "acknowledgedAt": time.time(),
    }


def run_uploads(api: Api, args, stop, sleep=time.sleep) -> Stats:
    """Uploads until `stop()` is true, appending each acknowledged upload to the ledger."""
    stats = Stats()
    run = uuid.uuid4().hex[:8]
    with open(args.ledger, "a", encoding="utf-8") as ledger:
        sequence = 0
        while not stop():
            sequence += 1
            body = os.urandom(args.size_kib * 1024)
            upload = upload_one(api, args.folder, f"chaos-{run}-{sequence}", body, sleep)
            stats.record(upload.answers, upload.fenced_at, upload.fence_ended_at)
            if upload.answers[-1].status == 201:
                ledger.write(json.dumps(ledger_entry(upload.answers[-1], upload.name, body)) + "\n")
                ledger.flush()
            write_json(args.stats, asdict(stats))
            sleep(args.pause_ms / 1000)
    return stats


def download_digest(api: Api, file_id: str, sleep=time.sleep) -> tuple[int, str | None, int]:
    """The final status of a download with retries, and the content's SHA-256 and size."""
    answers = with_retries(lambda: api.request("GET", f"/v1/files/{file_id}/content"), DOWNLOAD_ATTEMPTS, RETRY_PAUSE_S, sleep)
    last = answers[-1]
    if last.status != 200:
        return last.status, None, 0
    return 200, hashlib.sha256(last.body).hexdigest(), len(last.body)


def verify_entries(api: Api, entries: list[dict], sleep=time.sleep) -> dict:
    """Downloads every entry: `lost` did not come back, `mismatched` came back different."""
    lost, mismatched = [], []
    for entry in entries:
        status, digest, size = download_digest(api, entry["fileId"], sleep)
        if status != 200:
            lost.append({"fileId": entry["fileId"], "name": entry["name"], "status": status})
        elif digest != entry["sha256"] or size != entry["size"]:
            mismatched.append({"fileId": entry["fileId"], "name": entry["name"], "size": size})
    return {
        "checked": len(entries),
        "lost": lost,
        "mismatched": mismatched,
        # A ledger with nothing in it proves nothing.
        "ok": bool(entries) and not lost and not mismatched,
    }


def personal_root(api: Api) -> str:
    answer = api.request("GET", "/v1/drives")
    if answer.status != 200:
        raise SystemExit(f"GET /v1/drives answered {answer.status}")
    drives = answer.json()["drives"]
    return next(drive["rootId"] for drive in drives if drive["kind"] == "personal")


def create_folder(api: Api, name: str) -> str:
    payload = {"name": name, "parentId": personal_root(api), "kind": "folder"}
    answer = api.json("POST", "/v1/files", payload)
    if answer.status != 201:
        raise SystemExit(f"creating folder {name} answered {answer.status}: {answer.body[:200]!r}")
    return answer.json()["id"]


def parse_args(argv):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("prepare", "upload", "verify"):
        command = commands.add_parser(name)
        command.add_argument("--api", action="append", required=True)
        command.add_argument("--token-file", required=True)
    commands.choices["prepare"].add_argument("--name", required=True)
    upload = commands.choices["upload"]
    upload.add_argument("--folder", required=True)
    upload.add_argument("--ledger", required=True)
    upload.add_argument("--stats", required=True)
    upload.add_argument("--stop-file", required=True)
    upload.add_argument("--size-kib", type=int, default=64)
    upload.add_argument("--pause-ms", type=int, default=200)
    verify = commands.choices["verify"]
    verify.add_argument("--ledger", required=True)
    verify.add_argument("--out", default="-")
    return parser.parse_args(argv)


def main(argv=None) -> int:
    args = parse_args(argv)
    api = Api(args.api, read_token(args.token_file))
    if args.command == "prepare":
        print(create_folder(api, args.name))
        return 0
    if args.command == "upload":
        Path(args.ledger).touch()
        run_uploads(api, args, lambda: Path(args.stop_file).exists())
        return 0
    result = verify_entries(api, read_jsonl(args.ledger))
    write_json(args.out, result)
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
