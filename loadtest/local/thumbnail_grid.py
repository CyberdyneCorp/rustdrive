#!/usr/bin/env python3
"""A folder of photos opened while other jobs run (thumbnails task 6.2), driven by thumbnail-load.sh.

    thumbnail_grid.py seed --api URL --token-file F --photo JPEG --count 500 --state STATE
    thumbnail_grid.py window --api URL --token-file F --state STATE --mode baseline|grid \
        --seconds S --out WINDOW
    thumbnail_grid.py summarize OUT_DIR

`seed` uploads COUNT copies of one JPEG into a folder `photos`, each made distinct by a JPEG
comment segment (so none shares a thumbnail with another, yet each decodes like the original),
and creates a file request. `window` runs the background load for S seconds: two small uploads a
second (each a `file.created` webhook delivery) and one 1 MiB file-request upload a second (a
`virus_scan` job, then a webhook delivery when it is released). In `grid` mode it also opens the
folder 5 s in: every tile asks for its thumbnail, six requests at a time, and a pending tile asks
again after 1, 2, 4 and 8 s as the web grid does; past that the driver keeps asking every 8 s
until every picture is there, so the fill time is known. `summarize` compares the job waits the
shell measured (`waits-<mode>-<round>.json`) and writes report.json.

Standard library only. Exits 1 from `summarize` when a criterion fails.
"""

from __future__ import annotations

import argparse
import json
import os
import statistics
import sys
import threading
import time
import urllib.error
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

GRID_DELAY_S = 5.0
GRID_PARALLEL = 6
BACKOFF_S = (1, 2, 4, 8)
FILL_TIMEOUT_S = 900.0
SCAN_BYTES = 1024 * 1024


def call(method: str, url: str, token: str | None = None, body: bytes | None = None,
         content_type: str | None = None) -> tuple[int, bytes]:
    headers = {}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    if content_type:
        headers["Content-Type"] = content_type
    request = urllib.request.Request(url, data=body, method=method, headers=headers)
    try:
        with urllib.request.urlopen(request, timeout=120) as res:
            return res.status, res.read()
    except urllib.error.HTTPError as err:
        return err.code, err.read()


def must(status: int, body: bytes, what: str) -> dict:
    if status >= 300:
        sys.exit(f"{what}: HTTP {status} {body[:300]!r}")
    return json.loads(body)


def variant(photo: bytes, n: int) -> bytes:
    """The photo with a comment segment after its start marker: other bytes, the same pixels."""
    text = f"rustdrive thumbnail load {n}".encode()
    segment = b"\xff\xfe" + (len(text) + 2).to_bytes(2, "big") + text
    return photo[:2] + segment + photo[2:]


def seed(args: argparse.Namespace) -> None:
    api, token = args.api, Path(args.token_file).read_text().strip()
    drives = must(*call("GET", f"{api}/v1/drives", token), "drives")["drives"]
    root = next(d["rootId"] for d in drives if d["kind"] == "personal")

    def folder(name: str) -> str:
        body = json.dumps({"name": name, "parentId": root, "kind": "folder"}).encode()
        return must(*call("POST", f"{api}/v1/files", token, body, "application/json"), name)["id"]

    photos, requests = folder("photos"), folder("requests")
    req = json.dumps({"title": "load"}).encode()
    created = must(*call("POST", f"{api}/v1/folders/{requests}/requests", token, req,
                         "application/json"), "file request")
    photo = Path(args.photo).read_bytes()

    def upload(n: int) -> dict:
        url = f"{api}/v1/files?uploadType=media&parentId={photos}&name=photo-{n:04d}.jpg"
        return must(*call("POST", url, token, variant(photo, n), "image/jpeg"), f"photo {n}")

    with ThreadPoolExecutor(8) as pool:
        files = list(pool.map(upload, range(args.count)))
    state = {
        "root": root,
        "request_token": created["token"],
        "photos": [f["id"] for f in files],
        "has_thumbnail": sum(1 for f in files if f.get("hasThumbnail")),
        "photo_bytes": len(photo),
    }
    Path(args.state).write_text(json.dumps(state))
    print(f"seeded {len(files)} photos of {len(photo)} bytes, "
          f"{state['has_thumbnail']} with hasThumbnail", file=sys.stderr)


class Load:
    """The background uploads, until `stop`."""

    def __init__(self, api: str, token: str, state: dict) -> None:
        self.api, self.token, self.state = api, token, state
        self.stop = threading.Event()
        self.counts = {"uploads": 0, "upload_errors": 0, "scans": 0, "scan_errors": 0}
        self.lock = threading.Lock()

    def count(self, key: str) -> None:
        with self.lock:
            self.counts[key] += 1

    def uploads(self) -> None:
        n = 0
        while not self.stop.wait(0.5):
            n += 1
            url = (f"{self.api}/v1/files?uploadType=media&parentId={self.state['root']}"
                   f"&name=note-{time.time_ns()}-{n}.txt")
            status, _ = call("POST", url, self.token, b"a note for the webhook", "text/plain")
            self.count("uploads" if status == 201 else "upload_errors")

    def scans(self) -> None:
        n = 0
        while not self.stop.wait(1.0):
            n += 1
            url = (f"{self.api}/v1/r/{self.state['request_token']}/uploads"
                   f"?name=scan-{time.time_ns()}-{n}.bin&uploaderName=Load")
            status, _ = call("POST", url, None, os.urandom(SCAN_BYTES), "application/octet-stream")
            self.count("scans" if status == 201 else "scan_errors")


class Grid:
    """Every tile of the folder asking for its thumbnail, six at a time."""

    def __init__(self, api: str, token: str, photos: list[str]) -> None:
        self.api, self.token = api, token
        self.due = {photo: 0.0 for photo in photos}  # photo -> when it asks next
        self.asked = {photo: 0 for photo in photos}
        self.ready: dict[str, float] = {}
        self.ready_on_ask: dict[str, int] = {}
        self.answers: dict[str, int] = {}
        self.lock = threading.Lock()

    def next_photo(self, deadline: float) -> str | None:
        while time.monotonic() < deadline:
            with self.lock:
                waiting = [p for p in self.due if p not in self.ready]
                if not waiting:
                    return None
                now = time.monotonic()
                due = [p for p in waiting if self.due[p] <= now]
                if due:
                    photo = min(due, key=self.due.__getitem__)
                    self.due[photo] = float("inf")  # being asked
                    return photo
            time.sleep(0.05)
        return None

    def ask(self, photo: str, started: float) -> None:
        status, _ = call("GET", f"{self.api}/v1/files/{photo}/thumbnail", self.token)
        with self.lock:
            self.answers[str(status)] = self.answers.get(str(status), 0) + 1
            self.asked[photo] += 1
            if status == 200:
                self.ready[photo] = time.monotonic() - started
                self.ready_on_ask[photo] = self.asked[photo]
            elif status == 202:
                tries = self.asked[photo]
                self.due[photo] = time.monotonic() + BACKOFF_S[min(tries, len(BACKOFF_S)) - 1]
            else:
                self.ready[photo] = float("nan")  # refused: the tile keeps its icon

    def run(self) -> dict:
        started = time.monotonic()
        deadline = started + FILL_TIMEOUT_S

        def tile() -> None:
            while (photo := self.next_photo(deadline)) is not None:
                self.ask(photo, started)

        threads = [threading.Thread(target=tile) for _ in range(GRID_PARALLEL)]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join()
        times = sorted(t for t in self.ready.values() if t == t)
        return {
            "tiles": len(self.due),
            "pictures": len(times),
            "fill_seconds": round(times[-1], 2) if times else None,
            "median_tile_seconds": round(statistics.median(times), 2) if times else None,
            # What the web grid shows: a tile asks at most 1 + len(BACKOFF_S) times, then keeps
            # its icon until the folder is opened again.
            "shown_by_web_grid": sum(1 for n in self.ready_on_ask.values()
                                     if n <= 1 + len(BACKOFF_S)),
            "answers": self.answers,
            "requests": sum(self.asked.values()),
        }


def window(args: argparse.Namespace) -> None:
    api, token = args.api, Path(args.token_file).read_text().strip()
    state = json.loads(Path(args.state).read_text())
    load = Load(api, token, state)
    workers = [threading.Thread(target=load.uploads), threading.Thread(target=load.scans)]
    start = time.time()
    for worker in workers:
        worker.start()
    grid_result = None
    if args.mode == "grid":
        time.sleep(GRID_DELAY_S)
        grid_result = Grid(api, token, state["photos"]).run()
    remaining = start + args.seconds - time.time()
    if remaining > 0:
        time.sleep(remaining)
    load.stop.set()
    for worker in workers:
        worker.join()
    end = time.time()
    result = {"mode": args.mode, "start": start, "end": end, "load": load.counts,
              "grid": grid_result}
    Path(args.out).write_text(json.dumps(result, indent=2))
    print(json.dumps(result), file=sys.stderr)


def median(values: list[float]) -> float | None:
    values = [v for v in values if v is not None]
    return round(statistics.median(values), 3) if values else None


def summarize(args: argparse.Namespace) -> int:
    out = Path(args.dir)
    kinds: dict[str, dict[str, dict[str, list]]] = {}
    for path in sorted(out.glob("waits-*-*.json")):
        mode = path.stem.split("-")[1]
        for row in json.loads(path.read_text()):
            per = kinds.setdefault(row["kind"], {}).setdefault(mode, {"p50": [], "p95": [],
                                                                      "max": [], "jobs": []})
            for key in ("p50", "p95", "max", "jobs"):
                per[key].append(row[key])
    grids = [json.loads(p.read_text())["grid"] for p in sorted(out.glob("window-grid-*.json"))]
    report = {"kinds": {}, "grid": grids, "passed": True}
    for kind, modes in sorted(kinds.items()):
        entry = {mode: {k: median(v) if k != "jobs" else v for k, v in m.items()}
                 for mode, m in modes.items()}
        if kind != "thumbnail" and {"baseline", "grid"} <= modes.keys():
            longer = entry["grid"]["p95"] > entry["baseline"]["p95"]
            entry["waits_longer"] = longer
            report["passed"] = report["passed"] and not longer
        report["kinds"][kind] = entry
    all_made = all(g and g["pictures"] == g["tiles"] for g in grids)
    report["all_pictures_made"] = all_made
    report["passed"] = report["passed"] and all_made and bool(grids)
    text = json.dumps(report, indent=2)
    (out / "report.json").write_text(f"{text}\n")
    print(text)
    return 0 if report["passed"] else 1


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)
    s = sub.add_parser("seed")
    w = sub.add_parser("window")
    for p in (s, w):
        p.add_argument("--api", required=True)
        p.add_argument("--token-file", required=True)
        p.add_argument("--state", required=True)
    s.add_argument("--photo", required=True)
    s.add_argument("--count", type=int, default=500)
    w.add_argument("--mode", choices=["baseline", "grid"], required=True)
    w.add_argument("--seconds", type=float, required=True)
    w.add_argument("--out", required=True)
    m = sub.add_parser("summarize")
    m.add_argument("dir")
    args = parser.parse_args()
    if args.command == "seed":
        seed(args)
    elif args.command == "window":
        window(args)
    else:
        return summarize(args)
    return 0


if __name__ == "__main__":
    sys.exit(main())
