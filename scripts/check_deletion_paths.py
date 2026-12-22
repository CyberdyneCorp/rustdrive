#!/usr/bin/env python3
"""Fails when something can delete content and is not in scripts/deletion_paths.toml (retention R5).

A legal hold is only as good as the list of ways content can go. This finds every one of them in
the production code and the migrations, and fails unless each is registered with its row of the
deletion-path table (P1 to P30), so whoever adds one must say how it treats kept content. The
Postgres sweep (crates/adapters/postgres/tests/deletion_paths.rs) then runs each row.

A site is written `<file>::<function> <what>`, with ` xN` when the function does it N times:

- `sql:<table>`     a DELETE, TRUNCATE or DROP TABLE of nodes, versions, blobs, drives, tenants or
                    tenant_keks; `sql:*` when the table's name is put in at run time
- `erase:<table>`   SQL that erases a blob's wrapped key or changes a tenant key's state
- `.<method>`       a call that deletes rows or keys: the repositories' delete_nodes,
                    delete_subtree, destroy, set_kek_state, the functions every delete of a
                    subtree goes through (delete_subtree_rows, remove_part, remove_quarantined,
                    commit_part, delete_trash_root), and drop_derived, drop_thumbnails and
                    drop_insights, which end what was derived from content (thumbnails TH8,
                    ai-metadata-pipeline AI10)
- `<receiver>.delete`  a repository's or a blob store's delete, by what it is called on
- `cascade:<table>` a foreign key by which one of the six tables loses rows ON DELETE CASCADE
                    (in a migration: `<file> cascade:<table>`)

Also, a subtree changes parent only through crates/application/src/retention/moves.rs, which keeps
the holds it leaves (R7).

Comments and test code are ignored. Usage: scripts/check_deletion_paths.py [--root <repo>]
"""

from __future__ import annotations

import re
import sys
import tomllib
from collections import Counter
from dataclasses import dataclass, field
from functools import cache
from pathlib import Path

from check_plaintext_boundary import code_only

REGISTRY = "scripts/deletion_paths.toml"
CODE = ["crates/application/src", "crates/interfaces", "crates/adapters", "crates/bin"]
MIGRATIONS = ["migrations", "migrations-catalog"]
GATES = {"refuse", "skip", "allow", "unreachable"}
FIRST_ROWS = [f"P{n}" for n in range(1, 31)]
MOVES = "crates/application/src/retention/moves.rs"

TABLES = r"(?:nodes|versions|blobs|drives|tenants|tenant_keks)"
NAME = rf"(?:ONLY\s+)?(?:IF\s+EXISTS\s+)?(?:\"?public\"?\.)?\"?({TABLES})\b\"?"
# The table's name follows the statement's text: `{table}`, `%I`, or the end of the literal.
DYNAMIC = r"(\{|%[IsL]|\"|'|\$)"
SQL_DELETE = re.compile(
    rf"\b(?:(?:DELETE\s+FROM|TRUNCATE(?:\s+TABLE)?|DROP\s+TABLE)\s+{NAME}|DELETE\s+FROM\s*{DYNAMIC})",
    re.I,
)
UPDATE = re.compile(rf"\bUPDATE\s+{NAME}([^;]*)", re.I)
# What in an UPDATE makes content unreadable; replacing a wrapped key (rotation) does not.
ERASES = {
    "blobs": re.compile(r"\bwrapped_dek\s*=\s*NULL\b", re.I),
    "tenant_keks": re.compile(r"\bstate\s*=", re.I),
}
CALL = re.compile(
    r"(?:\.\s*(delete_nodes|delete_subtree|destroy|set_kek_state|commit_part|delete_trash_root)"
    r"|(?<!fn )\b(delete_subtree_rows|remove_part|remove_quarantined|drop_thumbnails|drop_insights|drop_derived))\s*\("
)
DELETE_CALL = re.compile(r"(\w+(?:\(\))?)\s*\.\s*delete\s*\(")
MOVE_CALL = re.compile(r"\.\s*(move_subtree|restore_subtree)\s*\(")
FUNCTION = re.compile(r"\bfn\s+(\w+)")
ITEM = re.compile(r"^(?:pub(?:\([^)]*\))?\s+)?(?:const|static)\s+(\w+)", re.M)
TEST_MODULE = re.compile(r"#\[cfg\((?:test|any\(test[^\]]*)\)\]\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+\w+\s*\{")
STATEMENT = re.compile(rf"\b(?:CREATE\s+TABLE|ALTER\s+TABLE)\s+(?:IF\s+NOT\s+EXISTS\s+)?{NAME}", re.I)
CASCADE = re.compile(r"\bON\s+DELETE\s+CASCADE\b", re.I)


@dataclass
class Registry:
    """The registry file: its rows, and every registered site with the rows that name it."""

    rows: list[dict] = field(default_factory=list)
    sites: dict[str, list[str]] = field(default_factory=dict)
    harmless: dict[str, str] = field(default_factory=dict)
    errors: list[str] = field(default_factory=list)


def is_test_code(rel: str) -> bool:
    parts = rel.split("/")
    return (
        parts[-1] in {"tests.rs", "testing.rs", "contract.rs"}
        or parts[-1].endswith(("_tests.rs", "_contract.rs"))
        or any(p in {"tests", "fakes", "target", "examples"} or p.endswith("_tests") for p in parts[:-1])
    )


def without_test_modules(code: str) -> str:
    """The code without its inline `#[cfg(test)] mod … { … }`, found by the closing brace in the
    first column (rustfmt's layout)."""
    while match := TEST_MODULE.search(code):
        end = code.find("\n}", match.end())
        code = code[: match.start()] + (code[end + 2 :] if end >= 0 else "")
    return code


def sql_comments_removed(text: str) -> str:
    return re.sub(r"--[^\n]*|/\*.*?\*/", "", text, flags=re.S)


def owner(code: str, at: int) -> str:
    """The function, or the constant outside one, that `at` is in."""
    function = None
    for function in FUNCTION.finditer(code, 0, at):
        pass
    item = None
    for item in ITEM.finditer(code, 0, at):
        pass
    if item and (not function or item.start() > function.start()):
        return item.group(1)
    return function.group(1) if function else "-"


@cache
def rust_sites(rel: str, text: str) -> tuple[list[str], list[str]]:
    """The deletions in a source file, and its moves that bypass the holds."""
    code = without_test_modules(code_only(text))
    # A string continued on the next line reads as one.
    code = re.sub(r"\\\n\s*", " ", code)
    found = [(m.start(), f"sql:{(m.group(1) or '*').lower()}") for m in SQL_DELETE.finditer(code)]
    for match in UPDATE.finditer(code):
        table = match.group(1).lower()
        if table in ERASES and ERASES[table].search(match.group(2)):
            found.append((match.start(), f"erase:{table}"))
    for match in CALL.finditer(code):
        found.append((match.start(), f".{match.group(1) or match.group(2)}"))
    found += [(m.start(), f"{m.group(1)}.delete") for m in DELETE_CALL.finditer(code)]
    moves = [] if rel == MOVES else [(m.start(), f".{m.group(1)}") for m in MOVE_CALL.finditer(code)]
    return tuple([f"{rel}::{owner(code, at)} {what}" for at, what in part] for part in (found, moves))


def sql_sites(rel: str, text: str) -> list[str]:
    sql = sql_comments_removed(text)
    found = [f"{rel} sql:{(m.group(1) or '*').lower()}" for m in SQL_DELETE.finditer(sql)]
    for statement in sql.split(";"):
        table = STATEMENT.search(statement)
        if table:
            found += [f"{rel} cascade:{table.group(1).lower()}"] * len(CASCADE.findall(statement))
    return found


def sources(root: Path):
    """(path, text) of the production Rust code and of the migrations."""
    for scope, pattern in [(s, "*.rs") for s in CODE] + [(s, "*.sql") for s in MIGRATIONS]:
        for path in sorted((root / scope).rglob(pattern)):
            rel = path.relative_to(root).as_posix()
            if not is_test_code(rel):
                yield rel, path.read_text(encoding="utf-8")


def scan(root: Path) -> tuple[Counter, list[str]]:
    """Every deletion site with how often it occurs, and the moves that bypass the holds."""
    sites: Counter = Counter()
    moves = []
    for rel, text in sources(root):
        if rel.endswith(".sql"):
            sites.update(sql_sites(rel, text))
            continue
        deletions, bypasses = rust_sites(rel, text)
        sites.update(deletions)
        moves += bypasses
    return sites, moves


def load(root: Path) -> Registry:
    registry = Registry()
    data = tomllib.loads((root / REGISTRY).read_text(encoding="utf-8"))
    registry.harmless = data.get("harmless", {})
    registry.rows = data.get("path", [])
    ids = Counter(row.get("id") for row in registry.rows)
    registry.errors += [f"{i}: registered {n} times" for i, n in ids.items() if n > 1]
    registry.errors += [f"{i}: the row is missing" for i in FIRST_ROWS if i not in ids]
    for row in registry.rows:
        registry.errors += row_errors(root, row)
        for site in row.get("sites", []):
            registry.sites.setdefault(site, []).append(row.get("id"))
    for part in data.get("part", []):
        if not part.get("why"):
            registry.errors.append(f"{part.get('sites')}: a part of other rows says why")
        for site in part.get("sites", []):
            registry.sites.setdefault(site, []).append("part")
    return registry


def row_errors(root: Path, row: dict) -> list[str]:
    name = row.get("id", "a row without an id")
    errors = []
    if row.get("gate") not in GATES:
        errors.append(f"{name}: unknown gate {row.get('gate')!r}, not one of {sorted(GATES)}")
    if row.get("pending"):
        if row.get("sites") or row.get("entry"):
            errors.append(f"{name}: pending, yet it names code: remove `pending`")
        return errors
    if not row.get("entry") and not row.get("none"):
        errors.append(f"{name}: names no `entry` function and does not say why (`none`)")
    for entry in row.get("entry", []):
        path, _, function = entry.partition("::")
        source = root / path
        if not source.is_file() or not re.search(
            rf"\bfn\s+{re.escape(function)}\b", code_only(source.read_text(encoding="utf-8"))
        ):
            errors.append(f"{name}: stale entry {entry}")
    return errors


def spelled(site: str, count: int) -> str:
    return site if count == 1 else f"{site} x{count}"


def violations(root: Path) -> list[str]:
    registry = load(root)
    found, moves = scan(root)
    errors = list(registry.errors)
    errors += [f"{m}: moves a subtree without its holds; use retention::{m.rsplit('.', 1)[1]}" for m in moves]
    actual, harmless = set(), set()
    for site, count in sorted(found.items()):
        receiver = site.rsplit(" ", 1)[1].removesuffix(".delete")
        if receiver in registry.harmless:
            harmless.add(receiver)
            continue
        actual.add(spelled(site, count))
    errors += [f"unregistered: {site}" for site in sorted(actual - registry.sites.keys())]
    errors += [
        f"stale: {site} ({', '.join(rows)}) is not in the code"
        for site, rows in sorted(registry.sites.items())
        if site not in actual
    ]
    errors += [f"stale: nothing calls {r}.delete" for r in sorted(registry.harmless.keys() - harmless)]
    return errors


def main(argv: list[str]) -> int:
    root = Path(argv[argv.index("--root") + 1]) if "--root" in argv else Path.cwd()
    found = violations(root)
    for line in found:
        print(f"deletion paths: {line}", file=sys.stderr)
    if found:
        print(f"register each in {REGISTRY}, with its row and gate, and give the row a case in the sweep", file=sys.stderr)
        return 1
    print("deletion paths OK")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
