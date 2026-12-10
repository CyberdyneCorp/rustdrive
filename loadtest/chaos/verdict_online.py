"""The phase-9 chaos scenarios' verdicts (task 8.3, W2-SCALE; docs/ops/chaos.md#phase-9-online-moves).

verdict.py wires them as subcommands; each takes what a scenario script wrote and returns a JSON
object with `ok`:

- `online_move` (online_move_under_load.sh): the online move exited 0 and cut over, in online
  mode; its fence attempts, read from the step timeline (`timeline`), each from entering
  `fencing` to leaving the fenced steps, have a p99 (nearest rank) within the kind threshold,
  and the last one cut over.
- `replication`: both shards answered and hold no replication object of an online move
  (publications, subscriptions, slots, origins, `move_replication` records).
- `subscriber_kill` (subscriber_kill.sh): the destination's server was killed while the move
  synced (`syncing` or `catching_up`) and came back; the move then cut over or aborted, and the
  catalog places the tenant where that outcome leaves it.
- `slot_over_limit` (slot_over_limit.sh): with the subscriber stalled, the move aborted because
  its slots retained their share of `max_slot_wal_keep_size`, before any slot was `lost` (or
  `unreserved`, the state before it); the slots never retained the whole limit and the source's
  `pg_wal` stayed within `max_slot_wal_keep_size` + `max_wal_size`.
- `mover_kill` (mover_kill_online.sh): the mover was killed in every online step asked for, and
  each time another node took the move over; the move then cut over onto its destination.
"""

from __future__ import annotations

import math

# The fenced steps of an online move; leaving them ends a fence attempt (L16).
FENCE_STEPS = ("fencing", "draining", "final_sync", "verifying", "cutting_over")
# Steps an attempt that cut over continues with.
CUT_OVER_STEPS = ("post_verifying", "cleanup_pending", "done")
MOVED_STEPS = ("cleanup_pending", "done")
RESTED_STEPS = ("cleanup_pending", "done", "aborted")
# A move killed mid-sync: the subscription copies (`syncing`) or streams (`catching_up`).
SYNC_STEPS = ("syncing", "catching_up")
# Slot states past the limit: `unreserved` WAL goes at the next checkpoint, then the slot is lost.
LOST_STATES = ("unreserved", "lost")
# The abort reason the retained-WAL check gives (application/src/tenancy/moves/online/mod.rs).
RETAINED_WAL_REASON = "max_retained_wal_fraction"
# Kind threshold of an online fence, in seconds: move.online.max_fence_seconds (5), past which
# a move unfences. The reference cluster's target is a p99 under 2 s (tasks.md 9.3).
KIND_FENCE_LIMIT_S = 5.0


def parse_timeline(lines: list[str]) -> list[dict]:
    """watch_move's lines (`unix_ms<TAB>step<TAB>lease_owner<TAB>fence_attempts`) as dicts."""
    rows = []
    for line in lines:
        fields = line.rstrip("\n").split("\t")
        if len(fields) >= 2 and fields[0].isdigit():
            rows.append({"ms": int(fields[0]), "step": fields[1], "owner": (fields[2:3] or [""])[0]})
    return rows


def fence_attempts(rows: list[dict]) -> list[dict]:
    """Each fence attempt: when the move entered `fencing`, when it left the fenced steps (None
    while it still was in them), and the step it left them for."""
    attempts: list[dict] = []
    current = None
    for row in rows:
        fenced = row["step"] in FENCE_STEPS
        if fenced and current is None:
            current = {"start_ms": row["ms"], "end_ms": None, "ended_in": None}
            attempts.append(current)
        elif not fenced and current is not None:
            current.update(end_ms=row["ms"], ended_in=row["step"])
            current = None
    for attempt in attempts:
        end = attempt["end_ms"]
        attempt["seconds"] = None if end is None else round((end - attempt["start_ms"]) / 1000, 3)
    return attempts


def p99(values: list[float]) -> float | None:
    """The nearest-rank 99th percentile."""
    if not values:
        return None
    ordered = sorted(values)
    return ordered[max(0, math.ceil(0.99 * len(ordered)) - 1)]


def status_field(status: str, name: str) -> str | None:
    """The first word after `name: ` on a line of `move-status`."""
    prefix = f"{name}: "
    for line in status.splitlines():
        if line.startswith(prefix):
            words = line[len(prefix):].split()
            return words[0] if words else None
    return None


def online_move(status: str, exit_code: int, rows: list[dict], ledger: dict | None, limit: float) -> dict:
    attempts = fence_attempts(rows)
    durations = [a["seconds"] for a in attempts if a["seconds"] is not None]
    fence_p99 = p99(durations)
    ledger = ledger or {}
    first, last = ledger.get("fenced_first"), ledger.get("fenced_last")
    step = status_field(status, "step")
    checks = {
        "exited_0": exit_code == 0,
        "cut_over": step in MOVED_STEPS,
        "online": status_field(status, "mode") == "online",
        "fenced": bool(attempts) and len(durations) == len(attempts),
        "last_attempt_cut_over": bool(attempts) and attempts[-1]["ended_in"] in CUT_OVER_STEPS,
        "fence_p99_within_limit": fence_p99 is not None and fence_p99 <= limit,
    }
    return {
        "step": step,
        "exit_code": exit_code,
        "fence_attempts": attempts,
        "fence_p99_s": fence_p99,
        "fence_max_s": max(durations, default=None),
        "fence_limit_s": limit,
        "client_fenced_s": round(last - first, 3) if first and last else None,
        "fenced_answers": ledger.get("fenced", 0),
        "checks": checks,
        "ok": all(checks.values()),
    }


def replication(rows: list[list[str]]) -> dict:
    """`shard<TAB>kind<TAB>count` rows (online.sh replication_objects)."""
    left = [
        {"shard": row[0], "kind": row[1], "count": int(row[2])}
        for row in rows
        if len(row) == 3 and row[2].strip().isdigit() and int(row[2]) != 0
    ]
    shards = sorted({row[0] for row in rows if len(row) == 3})
    unreadable = [row for row in rows if len(row) != 3 or not row[2].strip().isdigit()]
    return {
        "shards": shards,
        "left": left,
        "unreadable": unreadable,
        "ok": len(shards) >= 2 and not left and not unreadable,
    }


def placed_as_rested(final: dict) -> bool:
    """The catalog places the tenant where the move's outcome leaves it."""
    if final.get("step") in MOVED_STEPS:
        return final.get("shard") == final.get("to")
    return final.get("step") == "aborted" and final.get("shard") == final.get("from")


def subscriber_kill(kill: dict, final: dict) -> dict:
    checks = {
        "killed_mid_sync": kill.get("killed_in") in SYNC_STEPS,
        "server_back": bool(kill.get("back")),
        "rested": final.get("step") in RESTED_STEPS,
        "placed_as_rested": placed_as_rested(final),
    }
    return {"kill": kill, "final": final, "outcome": final.get("step"), "checks": checks, "ok": all(checks.values())}


def slot_over_limit(samples: list[dict], final: dict, limits: dict) -> dict:
    keep, max_wal = limits.get("keep_bytes", 0), limits.get("max_wal_bytes", 0)
    retained = max((s.get("retained", 0) for s in samples), default=0)
    pg_wal = max((s.get("pg_wal", 0) for s in samples), default=0)
    states = sorted({state for s in samples for state in s.get("statuses", []) if state})
    checks = {
        "aborted": final.get("step") == "aborted",
        "aborted_for_retained_wal": RETAINED_WAL_REASON in (final.get("error") or ""),
        "never_lost": bool(samples) and not set(states) & set(LOST_STATES),
        "retained_below_limit": keep > 0 and retained < keep,
        "source_disk_bounded": keep > 0 and 0 < pg_wal <= keep + max_wal,
        "placed_on_source": final.get("shard") == final.get("from"),
    }
    return {
        "samples": len(samples),
        "peak_retained_bytes": retained,
        "peak_pg_wal_bytes": pg_wal,
        "slot_states": states,
        "limits": limits,
        "final": final,
        "checks": checks,
        "ok": all(checks.values()),
    }


def mover_kill(kills: list[dict], targets: list[str], final: dict) -> dict:
    by_step = {kill.get("killed_in"): kill for kill in kills if kill.get("killed_in")}
    missed = [step for step in targets if step not in by_step]
    not_resumed = [
        kill for kill in kills
        if not (kill.get("killed") and kill.get("resumed")) or kill.get("resumed_by") == kill.get("owner")
    ]
    checks = {
        "killed_in_every_step": bool(targets) and not missed,
        "resumed_by_another_node": bool(kills) and not not_resumed,
        "cut_over": final.get("step") in MOVED_STEPS,
        "placed_on_destination": final.get("shard") == final.get("to"),
    }
    return {
        "kills": kills,
        "missed": missed,
        "not_resumed": not_resumed,
        "final": final,
        "checks": checks,
        "ok": all(checks.values()),
    }
