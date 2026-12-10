#!/usr/bin/env python3
"""Check the Grafana dashboards under deploy/dashboards (phase 7, task 3.6).

Usage: check_dashboards.py [--promtool PATH] [DASHBOARD.json ...]
       (default: every deploy/dashboards/*.json)

Structure: each file is a JSON dashboard whose uid is `rustdrive-<file stem>`, whose title starts
with `Rustdrive / `, tagged `rustdrive`, with a `datasource` variable of type prometheus; uids are
unique across files; panel ids are unique within a dashboard; panels fit the 24-column grid and do
not overlap; every query panel uses the `${datasource}` variable and has targets with an `expr`
and a unique `refId`.

Shards (phase 8, decision T22): a dashboard whose queries use `$shard` has a `shard` variable
that is multi-valued with an All option matching `.*` (so series without a `shard` label, from a
node of one database, still show), and uses it only as `shard=~"$shard"` (an `=` match breaks
with several shards selected).

PromQL: with --promtool, every `expr` (Grafana variables replaced by sample values) is written as a
recording rule to a temporary file and parsed by `promtool check rules`, so a syntax error fails
here instead of in a browser. Metric names are checked by scripts/check_metrics_contract.py.
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DASHBOARDS = ROOT / "deploy" / "dashboards"
DATASOURCE = "${datasource}"
GRID_COLUMNS = 24
# Grafana variables in queries: interval macros become a duration, anything else a regex.
INTERVAL_MACRO = re.compile(r"\$__(rate_)?interval|\$__range")
# `$name`, `${name}` or `${name:format}` (Grafana's format options).
VARIABLE = re.compile(r"\$(?:[A-Za-z_][A-Za-z0-9_]*|\{[A-Za-z_][A-Za-z0-9_]*(?::[a-z]+)?\})")
# The `shard` variable in any form; not `$shards` or `$shard_id`.
SHARD_USE = re.compile(r"\$(?:shard\b|\{shard(?::[a-z]+)?\})")
SHARD_FILTER = 'shard=~"$shard"'


def load(path: Path) -> tuple[dict | None, list[str]]:
    try:
        doc = json.loads(path.read_text())
    except (OSError, json.JSONDecodeError) as err:
        return None, [f"{path}: not valid JSON: {err}"]
    if not isinstance(doc, dict):
        return None, [f"{path}: the dashboard is not a JSON object"]
    return doc, []


def header_errors(path: Path, doc: dict) -> list[str]:
    errors = []
    if doc.get("uid") != f"rustdrive-{path.stem}":
        errors.append(f"{path}: uid must be 'rustdrive-{path.stem}'")
    if not str(doc.get("title", "")).startswith("Rustdrive / "):
        errors.append(f"{path}: title must start with 'Rustdrive / '")
    if "rustdrive" not in (doc.get("tags") or []):
        errors.append(f"{path}: needs the 'rustdrive' tag")
    variables = (doc.get("templating") or {}).get("list") or []
    if not any(v.get("name") == "datasource" and v.get("query") == "prometheus" for v in variables):
        errors.append(f"{path}: needs a 'datasource' variable of type prometheus")
    return errors


def all_panels(doc: dict) -> list[dict]:
    """Top-level panels plus those nested in collapsed rows."""
    panels = []
    for panel in doc.get("panels") or []:
        panels.append(panel)
        panels += panel.get("panels") or []
    return panels


def grid_errors(path: Path, panels: list[dict]) -> list[str]:
    errors, cells = [], {}
    for panel in panels:
        pos = panel.get("gridPos") or {}
        x, y, w, h = (pos.get(k) for k in ("x", "y", "w", "h"))
        if not all(isinstance(v, int) for v in (x, y, w, h)) or x < 0 or w < 1 or x + w > GRID_COLUMNS:
            errors.append(f"{path}: panel {panel.get('id')} has a gridPos outside the grid")
            continue
        for cell in ((cx, cy) for cx in range(x, x + w) for cy in range(y, y + h)):
            if cell in cells:
                errors.append(f"{path}: panel {panel.get('id')} overlaps panel {cells[cell]}")
                break
            cells[cell] = panel.get("id")
    return errors


def target_errors(path: Path, panel: dict) -> list[str]:
    where = f"{path}: panel {panel.get('id')} ({panel.get('title')})"
    targets = panel.get("targets") or []
    if not targets:
        return [f"{where}: has no targets"]
    errors = []
    if (panel.get("datasource") or {}).get("uid") != DATASOURCE:
        errors.append(f"{where}: datasource must be {DATASOURCE}")
    if any(not str(t.get("expr", "")).strip() for t in targets):
        errors.append(f"{where}: a target has no expr")
    refs = [t.get("refId") for t in targets]
    if len(set(refs)) != len(refs) or None in refs:
        errors.append(f"{where}: refIds must be present and unique")
    return errors


def panel_errors(path: Path, doc: dict) -> list[str]:
    panels = all_panels(doc)
    ids = [p.get("id") for p in panels]
    errors = [] if len(set(ids)) == len(ids) else [f"{path}: panel ids are not unique"]
    errors += grid_errors(path, panels)
    for panel in panels:
        if panel.get("type") != "row":
            errors += target_errors(path, panel)
    return errors


def expressions(doc: dict) -> list[str]:
    return [t["expr"] for p in all_panels(doc) for t in p.get("targets") or [] if t.get("expr")]


def shard_errors(path: Path, doc: dict) -> list[str]:
    """The `shard` variable: multi-valued, All as `.*`, used only as a regex label match."""
    exprs = [e for e in expressions(doc) if SHARD_USE.search(e)]
    if not exprs:
        return []
    variables = (doc.get("templating") or {}).get("list") or []
    shard = next((v for v in variables if v.get("name") == "shard"), None)
    if shard is None:
        return [f"{path}: queries use $shard but there is no 'shard' variable"]
    errors = []
    if not (shard.get("multi") and shard.get("includeAll") and shard.get("allValue") == ".*"):
        errors.append(f"{path}: the 'shard' variable must be multi-valued with an All value of '.*'")
    for expr in exprs:
        if len(SHARD_USE.findall(expr)) != expr.count(SHARD_FILTER):
            errors.append(f"{path}: use $shard only as {SHARD_FILTER}: {expr}")
    return errors


def sample_expr(expr: str) -> str:
    """The query with Grafana variables replaced, as Prometheus would receive it."""
    return VARIABLE.sub(".*", INTERVAL_MACRO.sub("5m", expr))


def promql_errors(promtool: str, exprs: list[str]) -> list[str]:
    """Parses every query with `promtool check rules`; one error line for the whole batch."""
    rules = [{"record": f"dashboard:query:{i}", "expr": sample_expr(e)} for i, e in enumerate(exprs)]
    with tempfile.TemporaryDirectory() as tmp:
        rules_file = Path(tmp) / "queries.json"
        # JSON is YAML: promtool reads it as a rules file.
        rules_file.write_text(json.dumps({"groups": [{"name": "dashboards", "rules": rules}]}))
        result = subprocess.run([promtool, "check", "rules", str(rules_file)], capture_output=True, text=True)
    if result.returncode == 0:
        return []
    return [f"dashboard queries do not parse:\n{result.stdout}{result.stderr}"]


def check(paths: list[Path], promtool: str | None = None) -> list[str]:
    errors, uids, exprs = [], {}, []
    for path in paths:
        doc, load_errors = load(path)
        errors += load_errors
        if doc is None:
            continue
        errors += header_errors(path, doc) + panel_errors(path, doc) + shard_errors(path, doc)
        uid = doc.get("uid")
        if uid in uids:
            errors.append(f"{path}: uid '{uid}' is also used by {uids[uid]}")
        uids[uid] = path
        exprs += expressions(doc)
    if promtool and exprs:
        errors += promql_errors(promtool, exprs)
    return errors


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--promtool", help="promtool binary: also parse every query")
    parser.add_argument("paths", nargs="*", type=Path)
    args = parser.parse_args(argv)
    paths = args.paths or sorted(DASHBOARDS.glob("*.json"))
    if not paths:
        print("no dashboards found", file=sys.stderr)
        return 1
    errors = check(paths, args.promtool)
    for error in errors:
        print(error, file=sys.stderr)
    if errors:
        return 1
    print(f"dashboards OK ({len(paths)} files)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
