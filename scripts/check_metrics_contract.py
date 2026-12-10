#!/usr/bin/env python3
"""Check the metrics contract and the files that reference metrics (phase 7, decision S12).

Usage: check_metrics_contract.py [--contract FILE] [PATH ...]
       (default contract: deploy/observability/metrics.yaml;
        default paths: deploy/dashboards deploy/alerts, skipped while they do not exist)

1. The contract must be well formed: every metric has a `rustdrive_` name, a type, a unit that
   matches its name, labels, roles from the contract's role list, an owner from its owner list and
   help text; counters end in `_total`, histograms list increasing buckets. No metric has a
   per-tenant label (phase 8, decision T22: series are per shard, never per tenant).
2. Every `rustdrive_*` token in a dashboard or rule file under PATH must be a contract name, or a
   histogram's `_bucket`/`_sum`/`_count` series (a summary's `_sum`/`_count`). Two forms are
   read specially: the metric part of a recording-rule name (`level:rustdrive_x:op`) may drop
   `_total`, and a regex name selector (`{__name__=~"rustdrive_gc_.*"}`) must be the prefix of
   a contract name. Directories are searched recursively; a file whose suffix is not in
   REFERENCE_SUFFIXES fails, so a new format cannot skip the check. Requires PyYAML.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_CONTRACT = ROOT / "deploy" / "observability" / "metrics.yaml"
DEFAULT_PATHS = (ROOT / "deploy" / "dashboards", ROOT / "deploy" / "alerts")

TYPES = {"counter", "gauge", "histogram", "summary"}
UNITS = {"bytes", "seconds", "none"}
REQUIRED = ("name", "type", "unit", "labels", "roles", "owner", "help")
OPTIONAL = ("label_values", "buckets", "condition")
SERIES_SUFFIXES = {"histogram": ("_bucket", "_sum", "_count"), "summary": ("_sum", "_count")}
RESERVED_LABELS = {"le", "quantile"}
# Per-tenant labels (decision T22): unbounded cardinality, and a scrape would list every tenant.
TENANT_LABELS = {"tenant", "tenant_id", "org", "org_id", "organization", "organization_id"}
REFERENCE_SUFFIXES = {".json", ".yaml", ".yml", ".rules", ".jsonnet", ".libsonnet", ".md"}

NAME = re.compile(r"^rustdrive_[a-z][a-z0-9_]*[a-z0-9]$")
LABEL = re.compile(r"^[a-z_][a-z0-9_]*$")
# A metric token: not preceded by an identifier character (a recording-rule prefix such as
# `job:` is fine), so `xrustdrive_a` is not a reference. `before`/`after` capture the characters
# around it that mark a recording-rule name (`:` on both sides) or a regex selector (`.*`, `.+`).
TOKEN = re.compile(r"(?P<before>:?)(?<![A-Za-z0-9_])(?P<name>rustdrive_[A-Za-z0-9_]+)(?P<after>:|\.[*+])?")


def load_yaml(path: Path) -> object:
    try:
        import yaml
    except ImportError:
        sys.exit("check_metrics_contract.py needs PyYAML (pip install pyyaml)")
    return yaml.safe_load(path.read_text())


def name_errors(name: str, kind: str, unit: str) -> list[str]:
    """Naming rules: prefix, `_total` on counters only, and the unit as the last word."""
    if not NAME.match(name):
        return [f"{name}: name must match {NAME.pattern}"]
    errors = []
    if (kind == "counter") != name.endswith("_total"):
        errors.append(f"{name}: counters, and only counters, end in _total")
    base = name.removesuffix("_total")
    for word in ("bytes", "seconds"):
        if (unit == word) != base.endswith(f"_{word}"):
            errors.append(f"{name}: unit '{unit}' does not match the name (unit '{word}' ends it in _{word})")
    return errors


def label_errors(name: str, metric: dict) -> list[str]:
    labels = metric.get("labels")
    if not isinstance(labels, list):
        return [f"{name}: labels must be a list"]
    errors = [f"{name}: bad label name '{label}'" for label in labels if not LABEL.match(str(label))]
    errors += [f"{name}: label '{label}' is reserved" for label in labels if label in RESERVED_LABELS]
    errors += [f"{name}: label '{label}' names a tenant (T22)" for label in labels if label in TENANT_LABELS]
    if len(set(labels)) != len(labels):
        errors.append(f"{name}: duplicate labels")
    label_values = metric.get("label_values") or {}
    if not isinstance(label_values, dict):
        return errors + [f"{name}: label_values must be a mapping"]
    for label, values in label_values.items():
        if label not in labels:
            errors.append(f"{name}: label_values names '{label}', which is not a label")
        elif not isinstance(values, list) or not values:
            errors.append(f"{name}: label_values of '{label}' must be a non-empty list")
    return errors


def bucket_errors(name: str, metric: dict) -> list[str]:
    buckets = metric.get("buckets")
    if metric.get("type") != "histogram":
        return [] if buckets is None else [f"{name}: only histograms have buckets"]
    if not isinstance(buckets, list) or not buckets:
        return [f"{name}: a histogram needs buckets"]
    if not all(isinstance(b, (int, float)) and b > 0 for b in buckets):
        return [f"{name}: buckets must be positive numbers"]
    if any(a >= b for a, b in zip(buckets, buckets[1:])):
        return [f"{name}: buckets must increase"]
    return []


def placement_errors(name: str, metric: dict, roles: set[str], owners: set[str]) -> list[str]:
    """Roles and owner: who exposes the metric and which stream records it."""
    errors = []
    metric_roles = metric.get("roles")
    if not isinstance(metric_roles, list) or not metric_roles:
        errors.append(f"{name}: roles must be a non-empty list")
    else:
        errors += [f"{name}: unknown role '{role}'" for role in metric_roles if role not in roles]
    owner = metric.get("owner")
    if not owner:
        errors.append(f"{name}: has no owner")
    elif owner not in owners:
        errors.append(f"{name}: owner '{owner}' is not in the contract's owners")
    return errors


def metric_errors(metric: object, roles: set[str], owners: set[str]) -> list[str]:
    if not isinstance(metric, dict):
        return [f"metric entry {metric!r} is not a mapping"]
    name = str(metric.get("name") or "<unnamed>")
    errors = [f"{name}: missing {field}" for field in REQUIRED if field != "owner" and field not in metric]
    errors += [f"{name}: unknown field '{field}'" for field in metric if field not in REQUIRED + OPTIONAL]
    kind, unit = metric.get("type"), metric.get("unit")
    if kind not in TYPES:
        errors.append(f"{name}: type must be one of {sorted(TYPES)}")
    if unit not in UNITS:
        errors.append(f"{name}: unit must be one of {sorted(UNITS)}")
    if "help" in metric and not metric["help"]:
        errors.append(f"{name}: help is empty")
    errors += name_errors(name, str(kind), str(unit))
    errors += label_errors(name, metric)
    errors += bucket_errors(name, metric)
    errors += placement_errors(name, metric, roles, owners)
    return errors


def contract_errors(contract: object) -> list[str]:
    """Every problem in the contract, one line each; empty when it is well formed."""
    if not isinstance(contract, dict):
        return ["the contract is not a mapping"]
    if contract.get("version") != 1:
        return ["the contract must declare version: 1"]
    roles, owners, metrics = contract.get("roles"), contract.get("owners"), contract.get("metrics")
    if not isinstance(roles, list) or not isinstance(owners, dict) or not isinstance(metrics, list):
        return ["the contract needs a roles list, an owners mapping and a metrics list"]
    errors = []
    for metric in metrics:
        errors += metric_errors(metric, set(roles), set(owners))
    names = [m.get("name") for m in metrics if isinstance(m, dict)]
    errors += [f"{name}: listed more than once" for name in sorted({n for n in names if names.count(n) > 1})]
    return errors


def known_series(contract: dict) -> set[str]:
    """Contract names plus the series a histogram or summary renders."""
    known = set()
    for metric in contract["metrics"]:
        known.add(metric["name"])
        known.update(metric["name"] + suffix for suffix in SERIES_SUFFIXES.get(metric["type"], ()))
    return known


def is_known(match: re.Match[str], known: set[str]) -> bool:
    name, before, after = match["name"], match["before"], match["after"]
    if after in (".*", ".+"):
        return any(series.startswith(name) for series in known)
    if before == ":" and after == ":":
        return name in known or f"{name}_total" in known
    return name in known


def reference_errors(path: Path, text: str, known: set[str]) -> list[str]:
    errors = []
    for number, line in enumerate(text.splitlines(), start=1):
        for match in TOKEN.finditer(line):
            if not is_known(match, known):
                errors.append(f"{path}:{number}: '{match['name']}' is not in the metrics contract")
    return errors


def reference_files(paths: list[Path]) -> list[Path]:
    files = []
    for path in paths:
        if path.is_dir():
            files += sorted(p for p in path.rglob("*") if p.is_file() and not p.name.startswith("."))
        else:
            files.append(path)
    return files


def file_errors(path: Path, known: set[str]) -> list[str]:
    if not path.is_file():
        return [f"{path}: not found"]
    if path.suffix not in REFERENCE_SUFFIXES:
        return [f"{path}: unrecognised file type; add its suffix to REFERENCE_SUFFIXES to check it"]
    return reference_errors(path, path.read_text(), known)


def check(contract_path: Path, paths: list[Path]) -> list[str]:
    contract = load_yaml(contract_path)
    errors = contract_errors(contract)
    if errors:
        return [f"{contract_path}: {error}" for error in errors]
    known = known_series(contract)
    for path in reference_files(paths):
        errors += file_errors(path, known)
    return errors


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--contract", type=Path, default=DEFAULT_CONTRACT)
    parser.add_argument("paths", nargs="*", type=Path)
    args = parser.parse_args(argv)
    paths = args.paths or [p for p in DEFAULT_PATHS if p.exists()]
    errors = check(args.contract, paths)
    for error in errors:
        print(error, file=sys.stderr)
    if errors:
        return 1
    print(f"metrics contract OK ({len(reference_files(paths))} referencing files checked)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
