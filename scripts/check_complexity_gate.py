#!/usr/bin/env python3
"""Checks that the cognitive-complexity gate is in force (task 14.4).

The measurement itself runs elsewhere: clippy's `cognitive_complexity` lint (threshold in
clippy.toml) in the CI clippy job, and eslint's `sonarjs/cognitive-complexity` in the web
workflow's lint step. This script keeps those from being loosened silently:

- clippy.toml sets `cognitive-complexity-threshold` at or below the backend limit;
- the workspace lints enable `clippy::cognitive_complexity`, and every crate inherits them;
- every Rust `allow` of the lint gives a `reason`, and every eslint-disable of the rule a
  description after `--`;
- web/eslint.config.js sets `sonarjs/cognitive-complexity` to an error at or below the
  frontend limit.

Run from the repository root: python3 scripts/check_complexity_gate.py
"""

from __future__ import annotations

import re
import sys
import tomllib
from pathlib import Path

BACKEND_LIMIT = 15
FRONTEND_LIMIT = 12

RUST_ALLOW = re.compile(r"#!?\[allow\(([^\]]*?clippy::cognitive_complexity[^\]]*?)\)\]", re.S)
ESLINT_DISABLE = re.compile(r"eslint-disable[^\n]*sonarjs/cognitive-complexity[^\n]*")
ESLINT_RULE = re.compile(r"'sonarjs/cognitive-complexity':\s*\[\s*'error'\s*,\s*(\d+)\s*\]")


def check_clippy(root: Path) -> list[str]:
    config = tomllib.loads((root / "clippy.toml").read_text())
    threshold = config.get("cognitive-complexity-threshold")
    if threshold is None or threshold > BACKEND_LIMIT:
        return [f"clippy.toml: cognitive-complexity-threshold must be <= {BACKEND_LIMIT}, is {threshold}"]
    return []


def check_workspace_lints(root: Path) -> list[str]:
    manifest = tomllib.loads((root / "Cargo.toml").read_text())
    level = manifest["workspace"]["lints"]["clippy"].get("cognitive_complexity")
    errors = []
    if level not in ("warn", "deny"):
        errors.append(f"Cargo.toml: clippy::cognitive_complexity must be warn or deny, is {level}")
    for member in manifest["workspace"]["members"]:
        crate = tomllib.loads((root / member / "Cargo.toml").read_text())
        if crate.get("lints", {}).get("workspace") is not True:
            errors.append(f"{member}/Cargo.toml: needs [lints] workspace = true")
    return errors


def check_rust_allows(root: Path) -> list[str]:
    errors = []
    for path in sorted((root / "crates").rglob("*.rs")):
        for allow in RUST_ALLOW.finditer(path.read_text()):
            if "reason" not in allow.group(1):
                errors.append(f"{path.relative_to(root)}: allow(clippy::cognitive_complexity) without a reason")
    return errors


def check_web(root: Path) -> list[str]:
    errors = []
    rule = ESLINT_RULE.search((root / "web" / "eslint.config.js").read_text())
    if rule is None or int(rule.group(1)) > FRONTEND_LIMIT:
        errors.append(f"web/eslint.config.js: sonarjs/cognitive-complexity must be an error at <= {FRONTEND_LIMIT}")
    for path in sorted((root / "web" / "src").rglob("*")):
        if path.suffix not in (".ts", ".js", ".svelte"):
            continue
        for disable in ESLINT_DISABLE.finditer(path.read_text()):
            if "--" not in disable.group(0):
                errors.append(f"{path.relative_to(root)}: eslint-disable of cognitive-complexity without a description")
    return errors


def main() -> int:
    root = Path.cwd()
    errors = check_clippy(root) + check_workspace_lints(root) + check_rust_allows(root) + check_web(root)
    for error in errors:
        print(f"error: {error}", file=sys.stderr)
    if errors:
        return 1
    print(f"cognitive-complexity gate in force: backend <= {BACKEND_LIMIT} (clippy), frontend <= {FRONTEND_LIMIT} (eslint)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
