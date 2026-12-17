#!/usr/bin/env python3
"""Fails when a locked crate has a known security advisory (docs/ci.md).

Asks https://osv.dev, which carries the RustSec and GitHub databases, about every crates.io package
of every Cargo.lock in the repository, or of the given ones. Only names and versions of public crates are sent.
Notices that a crate is unmaintained are not vulnerabilities and are left out. An advisory that
does not concern this product goes in ACCEPTED with the reason; an entry nothing needs any more
fails too.

Usage: scripts/check_advisories.py [LOCKFILE ...]
"""

from __future__ import annotations

import json
import subprocess
import sys
import tomllib
import urllib.request
from pathlib import Path

API = "https://api.osv.dev/v1"
BATCH = 500
# Advisory ID -> why it does not concern this product.
ACCEPTED: dict[str, str] = {}


def packages(lock: str) -> list[tuple[str, str]]:
    """The crates.io packages of a lock file's text, as (name, version)."""
    found = tomllib.loads(lock).get("package", [])
    return sorted({(p["name"], p["version"]) for p in found if p.get("source", "").startswith("registry+")})


def ask(path: str, body: dict | None = None) -> dict:
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(f"{API}/{path}", data, {"Content-Type": "application/json"})
    with urllib.request.urlopen(request, timeout=60) as answer:
        return json.load(answer)


def advisories(crates: list[tuple[str, str]], ask=ask) -> list[tuple[str, str]]:
    """(advisory ID, crate and version) for every crate that has one."""
    found = []
    for start in range(0, len(crates), BATCH):
        part = crates[start : start + BATCH]
        queries = [{"package": {"name": n, "ecosystem": "crates.io"}, "version": v} for n, v in part]
        results = ask("querybatch", {"queries": queries})["results"]
        if len(results) != len(part):
            raise ValueError("osv.dev did not answer for every crate")
        for (name, version), result in zip(part, results):
            found += [(v["id"], f"{name} {version}") for v in result.get("vulns", [])]
    return found


def is_notice(advisory: dict) -> bool:
    """Whether RustSec marks it as information only, such as `unmaintained`."""
    kinds = [a.get("database_specific", {}).get("informational") for a in advisory.get("affected", [])]
    return bool(kinds) and all(kind in ("unmaintained", "notice") for kind in kinds)


def violations(locks: list[str], accepted: dict[str, str], ask=ask) -> list[str]:
    crates = sorted({crate for lock in locks for crate in packages(lock)})
    if not crates:
        return ["no crates.io package found: is this a Cargo.lock?"]
    errors, used = [], set()
    for identifier, crate in advisories(crates, ask):
        if identifier in accepted:
            used.add(identifier)
            continue
        advisory = ask(f"vulns/{identifier}")
        if not is_notice(advisory):
            errors.append(f"{crate}: {identifier} {advisory.get('summary', '')}".rstrip())
    errors += [f"{identifier} is accepted but no locked crate has it: remove it" for identifier in sorted(set(accepted) - used)]
    return errors


def lock_files(root: Path) -> list[Path]:
    listed = subprocess.run(["git", "ls-files", "*Cargo.lock"], cwd=root, check=True, capture_output=True, text=True)
    return [root / name for name in listed.stdout.splitlines()]


def main() -> int:
    root = Path(__file__).resolve().parent.parent
    files = [Path(name) for name in sys.argv[1:]] or lock_files(root)
    errors = violations([file.read_text(encoding="utf-8") for file in files], ACCEPTED)
    for error in errors:
        print(f"error: {error}", file=sys.stderr)
    if not errors:
        print("advisories OK")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
