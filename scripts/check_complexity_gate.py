#!/usr/bin/env python3
"""Checks that the cognitive-complexity gate is in force (task 14.4).

The measurement itself runs elsewhere: clippy's `cognitive_complexity` lint (threshold in
clippy.toml) in the CI clippy job, and eslint's `sonarjs/cognitive-complexity` in the web
workflow's lint step. This script keeps those from being loosened silently:

- clippy.toml sets `cognitive-complexity-threshold` at or below the backend limit;
- the workspace lints enable `clippy::cognitive_complexity`, and every crate inherits them;
- every Rust `allow` or `expect` of the lint (also inside `cfg_attr`) gives a `reason`, and
  every eslint-disable of the rule a description after `--`;
- every setting of `sonarjs/cognitive-complexity` in web/eslint.config.js (there must be one)
  is an error at or below the frontend limit, so no later block or override loosens it.

Run from the repository root: python3 scripts/check_complexity_gate.py
"""

from __future__ import annotations

import re
import sys
import tomllib
from pathlib import Path

BACKEND_LIMIT = 15
FRONTEND_LIMIT = 12

RUST_ATTRIBUTE = re.compile(r"#!?\[\s*(?:allow|expect|cfg_attr)\s*\(")
ESLINT_DISABLE = re.compile(r"eslint-disable[^\n]*sonarjs/cognitive-complexity[^\n]*")
ESLINT_SETTING = re.compile(r"""['"]sonarjs/cognitive-complexity['"]\s*:\s*(\[[^\]]*\]|[^,}\n]+)""")
ESLINT_ERROR_AT = re.compile(r"""\[\s*['"]error['"]\s*,\s*(\d+)\s*\]""")


def attribute_body(text: str, start: int) -> str:
    """The text from `start` (just past an opening parenthesis) up to its matching one."""
    depth, index, in_string = 1, start, False
    while index < len(text) and depth:
        char = text[index]
        if in_string:
            in_string = char != '"' or text[index - 1] == "\\"
        elif char == '"':
            in_string = True
        else:
            depth += {"(": 1, ")": -1}.get(char, 0)
        index += 1
    return text[start : index - 1]


def unexplained_rust_exemptions(text: str) -> int:
    """How many `allow`/`expect` attributes of the lint (also inside `cfg_attr`) lack a reason."""
    bodies = (attribute_body(text, match.end()) for match in RUST_ATTRIBUTE.finditer(text))
    return sum(1 for body in bodies if "clippy::cognitive_complexity" in body and "reason" not in body)


def eslint_setting_errors(text: str) -> list[str]:
    """One error per setting of the rule that is not an error at or below the frontend limit."""
    settings = [match.group(1).strip() for match in ESLINT_SETTING.finditer(text)]
    if not settings:
        return ["sonarjs/cognitive-complexity is not configured"]
    errors = []
    for setting in settings:
        level = ESLINT_ERROR_AT.fullmatch(setting)
        if level is None or int(level.group(1)) > FRONTEND_LIMIT:
            errors.append(f"sonarjs/cognitive-complexity is {setting}, must be ['error', n] with n <= {FRONTEND_LIMIT}")
    return errors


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
        if unexplained_rust_exemptions(path.read_text()):
            errors.append(f"{path.relative_to(root)}: allow/expect(clippy::cognitive_complexity) without a reason")
    return errors


def check_web(root: Path) -> list[str]:
    config = (root / "web" / "eslint.config.js").read_text()
    errors = [f"web/eslint.config.js: {error}" for error in eslint_setting_errors(config)]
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
