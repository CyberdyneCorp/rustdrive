#!/usr/bin/env python3
"""Seed a Rustdrive server for the k6 scenarios, over the public API with the `rustdrive` CLI.

The profile's `seed` section (a thresholds file) says what to create in the token owner's
personal drive, under `drive:/loadtest-<profile>/`:

- `listing/`: `listing_files` small files, the folder listing.js pages through;
- `download/`: `download_files` files of `download_file_mib` MiB each, which download.js
  fetches;
- `uploads/`: an empty folder mixed.js uploads into.

The content is deterministic, and `rustdrive sync` uploads only what differs, so a second run
against the same server uploads nothing. The local copies live in --work (a temporary directory
by default; keep one with --work to skip regenerating large files). The CLI is signed in with
the access token alone, in a token file of a temporary configuration directory, and runs with
RUSTDRIVE_TOKEN_STORE=file, so it never reads or writes the OS keychain: a session the operator
signed in with to the same server is neither used nor changed.

The CLI sends its token over plain HTTP only to a loopback address. --insecure-http lifts that
for the --server host alone (RUSTDRIVE_INSECURE_HTTP_HOSTS, docs/authentication.md): for a
test client inside a cluster without TLS, such as the kind chaos run's client pod reaching the
api Service.

    LOADTEST_TOKEN=... seed.py --server http://127.0.0.1:18480 \
        --thresholds loadtest/thresholds/compose.json --rustdrive target/release/rustdrive \
        --out loadtest-out/seed.json

Writes the IDs the scenarios need as JSON to --out.
"""

from __future__ import annotations

import argparse
import json
import os
import random
import subprocess
import sys
import tempfile
from pathlib import Path
from urllib.parse import urlsplit

MIB = 1 << 20
# The CLI's opt-in for plain HTTP to hosts that are not loopback addresses.
INSECURE_HTTP_HOSTS = "RUSTDRIVE_INSECURE_HTTP_HOSTS"
BLOCK = 8 * MIB


def server_key(server: str) -> str:
    """The CLI's token-store key for a server URL (`server_key` in the client crate)."""
    return server.strip().rstrip("/")


def server_host(server: str) -> str:
    """`host` or `host:port` of a server URL, as RUSTDRIVE_INSECURE_HTTP_HOSTS lists it."""
    parts = urlsplit(server.strip())
    if not parts.hostname:
        raise SystemExit(f"--server {server} names no host")
    host = f"[{parts.hostname}]" if ":" in parts.hostname else parts.hostname
    return f"{host}:{parts.port}" if parts.port else host


def write_token_file(config_home: Path, server: str, token: str) -> None:
    """A CLI session holding only `token`: no refresh token, no expiry."""
    key = server_key(server)
    session = {"server": key, "issuer": key, "clientId": "loadtest", "tokens": {"accessToken": token}}
    directory = config_home / "rustdrive"
    directory.mkdir(parents=True, exist_ok=True)
    path = directory / "tokens.json"
    path.write_text(json.dumps({"sessions": {key: session}}))
    path.chmod(0o600)


def write_if_changed(path: Path, size: int, blocks) -> None:
    """Writes `size` bytes from `blocks` unless the file already has that size."""
    if path.exists() and path.stat().st_size == size:
        return
    with path.open("wb") as out:
        for block in blocks:
            out.write(block)


def random_blocks(seed: int, size: int):
    rng = random.Random(seed)
    left = size
    while left > 0:
        n = min(BLOCK, left)
        yield rng.randbytes(n)
        left -= n


def build_tree(root: Path, seed: dict) -> None:
    """The local folder `rustdrive sync` makes the remote one match."""
    listing, download, uploads = root / "listing", root / "download", root / "uploads"
    for folder in (listing, download, uploads):
        folder.mkdir(parents=True, exist_ok=True)
    for i in range(seed["listing_files"]):
        line = f"loadtest listing file {i}\n".encode()
        write_if_changed(listing / f"file-{i:05}.txt", len(line), [line])
    size = seed["download_file_mib"] * MIB
    for i in range(seed["download_files"]):
        write_if_changed(download / f"large-{i:03}.bin", size, random_blocks(i, size))


class Cli:
    """Runs `rustdrive` client commands against one server with a private configuration."""

    def __init__(self, binary: str, server: str, home: Path, insecure_http: bool = False):
        self.binary = binary
        self.server = server
        self.env = dict(os.environ)
        for name, sub in (("XDG_CONFIG_HOME", "config"), ("XDG_CACHE_HOME", "cache"), ("XDG_STATE_HOME", "state")):
            self.env[name] = str(home / sub)
        # The token file alone: with a keychain, a session saved there for the same server
        # would win over the token file.
        self.env["RUSTDRIVE_TOKEN_STORE"] = "file"
        self.env.pop("RUSTDRIVE_ORG", None)
        # Plain HTTP to the server alone, and only when asked; never inherited.
        self.env.pop(INSECURE_HTTP_HOSTS, None)
        if insecure_http:
            self.env[INSECURE_HTTP_HOSTS] = server_host(server)

    def run(self, *args: str) -> str:
        command = [self.binary, "--server", self.server, "--json", *args]
        result = subprocess.run(command, env=self.env, capture_output=True, text=True, check=False)
        if result.returncode != 0:
            raise SystemExit(f"`rustdrive {' '.join(args)}` failed ({result.returncode}): {result.stderr.strip()}")
        return result.stdout

    def ls(self, remote: str) -> list[dict]:
        return json.loads(self.run("ls", remote))


def by_name(nodes: list[dict]) -> dict[str, dict]:
    return {node["name"]: node for node in nodes}


def describe(cli: Cli, remote: str, profile: dict) -> dict:
    """What the scenarios need from the seeded folders, checked against the profile."""
    folders = by_name(cli.ls(remote))
    listing = cli.ls(f"{remote}/listing")
    downloads = sorted(cli.ls(f"{remote}/download"), key=lambda node: node["name"])
    seed = profile["seed"]
    if len(listing) != seed["listing_files"] or len(downloads) != seed["download_files"]:
        raise SystemExit(
            f"{remote} holds {len(listing)} listing and {len(downloads)} download files; "
            f"the profile asks for {seed['listing_files']} and {seed['download_files']}"
        )
    return {
        "profile": profile["name"],
        "remote": remote,
        "listing": {"folder_id": folders["listing"]["id"], "children": len(listing)},
        "download": {
            "files": [{"id": f["id"], "name": f["name"], "size": f["size"]} for f in downloads]
        },
        "uploads": {"folder_id": folders["uploads"]["id"]},
    }


def seed_server(cli: Cli, work: Path, profile: dict) -> dict:
    remote = f"drive:/loadtest-{profile['name']}"
    tree = work / "tree"
    build_tree(tree, profile["seed"])
    # The whole tree first, so every folder exists; then the two seeded folders exactly (a
    # smaller profile trashes the extra files). Earlier uploads of mixed.js stay.
    cli.run("sync", str(tree), remote)
    for folder in ("listing", "download"):
        cli.run("sync", "--delete", str(tree / folder), f"{remote}/{folder}")
    return describe(cli, remote, profile)


def token_from(args: argparse.Namespace) -> str:
    if args.token_file:
        return args.token_file.read_text().strip()
    token = os.environ.get("LOADTEST_TOKEN", "").strip()
    if not token:
        raise SystemExit("set LOADTEST_TOKEN or pass --token-file")
    return token


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--server", required=True, help="the Rustdrive base URL")
    parser.add_argument("--thresholds", required=True, type=Path, help="the profile (thresholds file)")
    parser.add_argument("--out", required=True, type=Path, help="where to write the seed JSON")
    parser.add_argument("--token-file", type=Path, help="a file holding the access token")
    parser.add_argument("--rustdrive", default=os.environ.get("LOADTEST_RUSTDRIVE", "rustdrive"),
                        help="the rustdrive binary (default: $LOADTEST_RUSTDRIVE or rustdrive)")
    parser.add_argument("--work", type=Path, help="keep the local copies here")
    parser.add_argument("--insecure-http", action="store_true",
                        help="let the CLI use plain HTTP to the --server host (a test cluster without TLS)")
    return parser.parse_args(argv)


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    profile = json.loads(args.thresholds.read_text())
    with tempfile.TemporaryDirectory(prefix="rustdrive-seed-") as tmp:
        home = Path(tmp)
        write_token_file(home / "config", args.server, token_from(args))
        work = args.work or home / "work"
        cli = Cli(args.rustdrive, args.server, home, insecure_http=args.insecure_http)
        seeded = seed_server(cli, work, profile)
    seeded["server"] = server_key(args.server)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(seeded, indent=2) + "\n")
    print(f"seeded {seeded['remote']}: {seeded['listing']['children']} listing files, "
          f"{len(seeded['download']['files'])} download files -> {args.out}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
