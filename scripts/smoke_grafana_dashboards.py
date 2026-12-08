#!/usr/bin/env python3
"""Provisioning smoke test for deploy/dashboards (phase 7, task 3.6). Needs Docker.

Usage: smoke_grafana_dashboards.py

Starts the pinned Grafana of deploy/dashboards/compose.smoke.yaml (project
rustdrive-p7-grafana-smoke, port DASHBOARDS_SMOKE_PORT, default 23300) with the provisioning files
of deploy/dashboards/provisioning, then checks that:
- every deploy/dashboards/*.json is listed in the "Rustdrive" folder and nothing else is;
- each dashboard served by Grafana is provisioned and has the file's title and panel count;
- Grafana logged no provisioning error.
The project is removed afterwards, whether the checks pass or not.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DASHBOARDS = ROOT / "deploy" / "dashboards"
COMPOSE = ["docker", "compose", "-f", str(DASHBOARDS / "compose.smoke.yaml")]
PORT = os.environ.get("DASHBOARDS_SMOKE_PORT", "23300")
BASE = f"http://127.0.0.1:{PORT}"
FOLDER = "Rustdrive"
STARTUP_SECONDS = 180


def get_json(path: str) -> object:
    with urllib.request.urlopen(f"{BASE}{path}", timeout=10) as response:
        return json.load(response)


def wait_healthy() -> None:
    deadline = time.monotonic() + STARTUP_SECONDS
    while time.monotonic() < deadline:
        try:
            if get_json("/api/health").get("database") == "ok":
                return
        except (urllib.error.URLError, ConnectionError, ValueError):
            pass
        time.sleep(2)
    raise TimeoutError(f"Grafana did not become healthy within {STARTUP_SECONDS} s")


def count_panels(dashboard: dict) -> int:
    panels = dashboard.get("panels") or []
    return len(panels) + sum(len(p.get("panels") or []) for p in panels)


def expected_dashboards() -> dict[str, dict]:
    files = sorted(DASHBOARDS.glob("*.json"))
    docs = (json.loads(path.read_text()) for path in files)
    return {doc["uid"]: doc for doc in docs}


def wait_listed(expected: set[str]) -> list[dict]:
    """The folder's search hits, once provisioning has listed as many dashboards as expected."""
    deadline = time.monotonic() + 60
    hits: list[dict] = []
    while time.monotonic() < deadline:
        hits = [h for h in get_json("/api/search?type=dash-db") if h.get("folderTitle") == FOLDER]
        if len(hits) >= len(expected):
            break
        time.sleep(2)
    return hits


def dashboard_errors(uid: str, doc: dict) -> list[str]:
    served = get_json(f"/api/dashboards/uid/{uid}")
    dashboard, meta = served.get("dashboard") or {}, served.get("meta") or {}
    errors = []
    if not meta.get("provisioned"):
        errors.append(f"{uid}: not marked as provisioned")
    if dashboard.get("title") != doc["title"]:
        errors.append(f"{uid}: served title {dashboard.get('title')!r}, file has {doc['title']!r}")
    if count_panels(dashboard) != count_panels(doc):
        errors.append(f"{uid}: served {count_panels(dashboard)} panels, the file has {count_panels(doc)}")
    return errors


def log_errors() -> list[str]:
    logs = subprocess.run([*COMPOSE, "logs", "--no-color", "grafana"], capture_output=True, text=True).stdout
    return [
        f"Grafana log: {line}"
        for line in logs.splitlines()
        if "level=error" in line and "provisioning" in line
    ]


def checks() -> list[str]:
    wait_healthy()
    expected = expected_dashboards()
    listed = {hit["uid"] for hit in wait_listed(set(expected))}
    errors = [f"{uid}: not loaded into the {FOLDER} folder" for uid in sorted(set(expected) - listed)]
    errors += [f"{uid}: in the {FOLDER} folder without a file" for uid in sorted(listed - set(expected))]
    for uid in sorted(set(expected) & listed):
        errors += dashboard_errors(uid, expected[uid])
    return errors + log_errors()


def main() -> int:
    try:
        # Inside the try: a partial `up` (port taken, container created but not started) is
        # still torn down.
        subprocess.run([*COMPOSE, "up", "-d"], check=True)
        errors = checks()
    finally:
        subprocess.run([*COMPOSE, "down", "-v", "--remove-orphans"], check=False)
    for error in errors:
        print(error, file=sys.stderr)
    if errors:
        return 1
    print(f"Grafana loaded {len(expected_dashboards())} dashboards")
    return 0


if __name__ == "__main__":
    sys.exit(main())
