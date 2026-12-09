#!/usr/bin/env python3
"""Scans captured telemetry for credentials and file content (phase 7, task 3.3).

Two commands, used by scripts/smoke/run.sh around the HTTP end-to-end suite:

  scan_telemetry.py receive --port PORT --out DIR
      An OTLP/HTTP collector on 127.0.0.1:PORT: every POST (`/v1/traces`) is written to DIR as
      one file of raw protobuf and answered `200` with an empty export response. Runs until
      killed.

  scan_telemetry.py scan [--needle TEXT]... [--needles-file FILE] PATH...
      Searches every file under the PATHs (server logs, the receiver's span files) as bytes for
      each needle (the suite's tokens, keys, passwords and fixture plaintext) and for anything
      shaped like a credential: a JSON Web Token, a bearer token, an S3 secret access key or an
      app password (40 or 32 upper-case base32 characters). Exits 1 naming the file, the kind
      and the offset of each finding, never the value; exits 2 when a PATH is missing or a
      directory among them holds no file (an exporter that never exported).

Span files are protobuf, but every attribute string is stored as plain UTF-8, so a byte search
finds a leaked value without decoding. Redacted values are `[redacted]`, which matches nothing.
Needs only the Python standard library.
"""

from __future__ import annotations

import argparse
import itertools
import re
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

# Credential shapes. Each must never match a redacted value, an ID or a hash that telemetry
# legitimately carries (UUIDs, lower-case hex trace IDs and SHA-256 digests, `RDK...` key IDs).
PATTERNS = {
    "json web token": re.compile(rb"eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}"),
    "bearer token": re.compile(rb"(?i)bearer\s+(?!\[redacted\])[A-Za-z0-9._~+/-]{8,}"),
    "credential secret": re.compile(rb"(?<![A-Z2-7])(?:[A-Z2-7]{40}|[A-Z2-7]{32})(?![A-Z2-7])"),
}

# Needles shorter than this would match by chance.
MIN_NEEDLE = 6


def findings(data: bytes, needles: list[bytes]) -> list[tuple[str, int]]:
    """(kind, offset) of every needle and credential shape in `data`."""
    found = [(f"needle #{i + 1}", m) for i, n in enumerate(needles) for m in _offsets(data, n)]
    for kind, pattern in PATTERNS.items():
        found.extend((kind, m.start()) for m in pattern.finditer(data))
    return sorted(found, key=lambda f: f[1])


def _offsets(data: bytes, needle: bytes):
    start = data.find(needle)
    while start != -1:
        yield start
        start = data.find(needle, start + 1)


def files_under(paths: list[str]) -> list[Path]:
    """Every regular file named or under a named directory, sorted. A named path that does not
    exist, is not a regular file or directory, or is a directory without a file is an error
    (`NothingToScan`): a capture that never arrived must not pass as clean."""
    out: list[Path] = []
    for path in map(Path, paths):
        found = sorted(p for p in path.rglob("*") if p.is_file()) if path.is_dir() else [path]
        found = [p for p in found if p.is_file()]
        if not found:
            raise NothingToScan(f"{path}: no file to scan")
        out.extend(found)
    return out


class NothingToScan(Exception):
    """A named path held nothing to scan."""


def load_needles(values: list[str], needles_file: str | None) -> list[bytes]:
    lines = values + (Path(needles_file).read_text().splitlines() if needles_file else [])
    needles = [line.strip().encode() for line in lines if line.strip()]
    short = [n for n in needles if len(n) < MIN_NEEDLE]
    if short:
        raise SystemExit(f"needles must be at least {MIN_NEEDLE} bytes; {len(short)} are not")
    return needles


def scan(args: argparse.Namespace) -> int:
    needles = load_needles(args.needle, args.needles_file)
    try:
        files = files_under(args.paths)
    except NothingToScan as err:
        print(f"scan_telemetry: {err}", file=sys.stderr)
        return 2
    total = 0
    for path in files:
        for kind, offset in findings(path.read_bytes(), needles):
            total += 1
            print(f"{path}: {kind} at byte {offset}", file=sys.stderr)
    if total:
        print(f"scan_telemetry: {total} finding(s) in {len(files)} file(s)", file=sys.stderr)
        return 1
    print(f"scan_telemetry: {len(files)} file(s) clean")
    return 0


def receiver(out: Path) -> type[BaseHTTPRequestHandler]:
    out.mkdir(parents=True, exist_ok=True)
    counter = itertools.count(1)
    lock = threading.Lock()

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self) -> None:  # noqa: N802 (the http.server API)
            body = self.rfile.read(int(self.headers.get("Content-Length", "0")))
            with lock:
                (out / f"spans-{next(counter):05d}.pb").write_bytes(body)
            self.send_response(200)
            self.send_header("Content-Type", "application/x-protobuf")
            self.send_header("Content-Length", "0")
            self.end_headers()

        def log_message(self, *_args) -> None:
            pass

    return Handler


def receive(args: argparse.Namespace) -> int:
    server = ThreadingHTTPServer(("127.0.0.1", args.port), receiver(Path(args.out)))
    server.serve_forever()
    return 0


def parse(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    rec = commands.add_parser("receive", help="collect OTLP/HTTP exports into a directory")
    rec.add_argument("--port", type=int, required=True)
    rec.add_argument("--out", required=True)
    rec.set_defaults(run=receive)
    sc = commands.add_parser("scan", help="search files for credentials and needles")
    sc.add_argument("--needle", action="append", default=[], help="a value that must not appear")
    sc.add_argument("--needles-file", help="one needle per line")
    sc.add_argument("paths", nargs="+")
    sc.set_defaults(run=scan)
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse(sys.argv[1:] if argv is None else argv)
    return args.run(args)


if __name__ == "__main__":
    sys.exit(main())
