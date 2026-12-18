#!/usr/bin/env python3
"""Fails when a blob reference count changes outside the version accounting (quotas Q9).

A stored version counts twice: one reference to its blob (decision D3) and its logical bytes
in the usage counters. `crates/application/src/content/accounting.rs` changes both together
(`reference_version`, `release_versions`); a direct `.add_refs(` call anywhere else in the
production code of the application, interfaces, adapters or binary would change one without
the other, and the counters would drift. Test code (`tests.rs`, `testing.rs`, the contract
suites `contract.rs`, `tests/` directories, the fakes) may seed reference counts directly.

Comments are ignored. Usage: scripts/check_version_accounting.py [--root <repo>]
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

from check_plaintext_boundary import code_only

SCOPES = ["crates/application/src", "crates/interfaces", "crates/adapters", "crates/bin"]
ALLOWED = {"crates/application/src/content/accounting.rs"}
CALL = re.compile(r"\.add_refs\s*\(")


def is_test_code(rel: str) -> bool:
    parts = rel.split("/")
    return (
        parts[-1] in {"tests.rs", "testing.rs", "contract.rs"}
        or "tests" in parts[:-1]
        or "fakes" in parts[:-1]
    )


def violations(root: Path) -> list[str]:
    found = []
    for scope in SCOPES:
        base = root / scope
        if not base.exists():
            continue
        for path in sorted(base.rglob("*.rs")):
            rel = path.relative_to(root).as_posix()
            if rel in ALLOWED or is_test_code(rel) or "/target/" in f"/{rel}":
                continue
            code = code_only(path.read_text(encoding="utf-8"))
            for match in CALL.finditer(code):
                line = code.count("\n", 0, match.start()) + 1
                found.append(f"{rel}:{line}: calls add_refs outside content::accounting")
    return found


def main(argv: list[str]) -> int:
    root = Path(argv[argv.index("--root") + 1]) if "--root" in argv else Path.cwd()
    found = violations(root)
    for line in found:
        print(f"version accounting bypassed: {line}", file=sys.stderr)
    if not found:
        print("version accounting OK")
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
