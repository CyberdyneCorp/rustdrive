#!/usr/bin/env python3
"""Which pod holds a singleton lock, such as the audit chain writer's `audit.writer` (task 5.3).

    leader.py sql --task audit.writer [--wait-seconds 120]
    leader.py pick --pods PODS.tsv [--locks LOCKS.txt] [--metrics DIR] [--task audit.writer]

Two sources, the metric first (decision S2):

- `rustdrive_singleton_held{task="..."}` is 1 on the holder's `/metrics` (W2-METRICS); the
  caller saves each pod's page as DIR/<pod>.prom.
- Until that metric exists, the lock itself: the session holding the advisory lock in
  `pg_locks` (namespace `0x5244_0001`, key the FNV-1a hash of the task name, as
  `crates/adapters/postgres/src/singleton.rs` takes it), with its `client_addr` and
  `application_name` from `pg_stat_activity`. The audit writer holds its lock only while a tick
  runs (milliseconds each second), so `sql --wait-seconds N` prints a `DO` block that samples
  every 10 ms for up to N seconds and reports the first holder as a notice,
  `chaos-holder|<client_addr>|<application_name>`; without it, a plain query answering
  `client_addr<TAB>application_name` rows. Both are read-only.

`pick` matches either to a pod of PODS.tsv (`name<TAB>ip` lines): a held metric names its pod;
a lock row matches by `application_name` (the local harness names each node's backends) and
then by the client address (a pod IP in Kubernetes). It prints the pod and exits 3 when no pod
holds the lock.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

SINGLETON_NAMESPACE = 0x5244_0001
NOT_HELD = 3


def lock_key(name: str) -> int:
    """The advisory-lock key of a singleton: FNV-1a over the name's bytes, 31 bits."""
    value = 0x811C9DC5
    for byte in name.encode():
        value = ((value ^ byte) * 0x01000193) & 0xFFFFFFFF
    return value & 0x7FFFFFFF


HOLDER_FROM = (
    "FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid "
    "WHERE l.locktype = 'advisory' AND l.granted AND l.objsubid = 2 "
    "AND l.classid::int8 = {namespace} AND l.objid::int8 = {key}"
)
NOTICE = re.compile(r"chaos-holder\|([^|]*)\|(.*)$", re.MULTILINE)


def holder_from(task: str) -> str:
    return HOLDER_FROM.format(namespace=SINGLETON_NAMESPACE, key=lock_key(task))


def holder_sql(task: str) -> str:
    return f"SELECT coalesce(host(a.client_addr), ''), a.application_name {holder_from(task)}"


def wait_sql(task: str, seconds: int) -> str:
    """A DO block sampling the holder every 10 ms. `pg_stat_activity` is a snapshot per
    transaction, so each sample clears it first."""
    return (
        "DO $chaos$ DECLARE holder record; BEGIN "
        f"FOR i IN 1..{seconds * 100} LOOP "
        "PERFORM pg_stat_clear_snapshot(); "
        "SELECT coalesce(host(a.client_addr), '') AS addr, a.application_name AS app INTO holder "
        f"{holder_from(task)} LIMIT 1; "
        "IF FOUND THEN RAISE NOTICE 'chaos-holder|%|%', holder.addr, holder.app; RETURN; END IF; "
        "PERFORM pg_sleep(0.01); "
        "END LOOP; END $chaos$;"
    )


def parse_locks(text: str) -> list[list[str]]:
    """Holder rows from `holder_sql` output (tab-separated) or `wait_sql` notices."""
    notices = [list(match) for match in NOTICE.findall(text)]
    if notices:
        return notices
    return [line.split("\t") for line in text.splitlines() if "\t" in line]


def held_value(text: str, task: str) -> float | None:
    """The value of `rustdrive_singleton_held{task=...}` in a Prometheus text page, if present."""
    pattern = re.compile(r'^rustdrive_singleton_held\{([^}]*)\}\s+(\S+)', re.MULTILINE)
    for labels, value in pattern.findall(text):
        if f'task="{task}"' in labels:
            return float(value)
    return None


def parse_tsv(text: str) -> list[list[str]]:
    return [line.split("\t") for line in text.splitlines() if line.strip()]


def pick_by_metrics(pages: dict[str, str], task: str) -> str | None:
    holders = sorted(pod for pod, text in pages.items() if (held_value(text, task) or 0) >= 1)
    return holders[0] if holders else None


def pick_by_locks(rows: list[list[str]], pods: list[list[str]]) -> str | None:
    by_name = {pod[0] for pod in pods}
    by_ip = {pod[1]: pod[0] for pod in pods if len(pod) > 1}
    for row in rows:
        address, app = (row + ["", ""])[:2]
        if app in by_name:
            return app
        if address in by_ip:
            return by_ip[address]
    return None


def read_pages(directory: str | None) -> dict[str, str]:
    if not directory or not Path(directory).is_dir():
        return {}
    return {page.stem: page.read_text() for page in Path(directory).glob("*.prom")}


def parse_args(argv):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    query = commands.add_parser("sql")
    query.add_argument("--task", default="audit.writer")
    query.add_argument("--wait-seconds", type=int, default=0)
    picker = commands.add_parser("pick")
    picker.add_argument("--task", default="audit.writer")
    picker.add_argument("--pods", required=True)
    picker.add_argument("--locks")
    picker.add_argument("--metrics")
    return parser.parse_args(argv)


def main(argv=None) -> int:
    args = parse_args(argv)
    if args.command == "sql":
        print(wait_sql(args.task, args.wait_seconds) if args.wait_seconds else holder_sql(args.task))
        return 0
    pods = parse_tsv(Path(args.pods).read_text())
    rows = parse_locks(Path(args.locks).read_text()) if args.locks else []
    holder = pick_by_metrics(read_pages(args.metrics), args.task) or pick_by_locks(rows, pods)
    if holder is None:
        return NOT_HELD
    print(holder)
    return 0


if __name__ == "__main__":
    sys.exit(main())
