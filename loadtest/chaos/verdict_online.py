"""The phase-9 chaos scenarios' verdicts (task 8.3, W2-SCALE; docs/ops/chaos.md#phase-9-online-moves).

verdict.py wires them as subcommands; each takes what a scenario script wrote and returns a JSON
object with `ok`:

- `online_move` (online_move_under_load.sh): the online move exited 0 and cut over, in online
  mode; its fence attempts that got the gate lock, read from the step timeline (`timeline`),
  each from entering `fencing` to leaving the fenced steps, have a p99 (nearest rank) within
  the kind threshold, none ran out of `move.online.max_fence_seconds` (it unfenced from `draining`, `final_sync` or
  `verifying`), at most `max_lock_failures` never got the gate lock (left `fencing` straight
  back for `catching_up`: fence starvation), and the last one cut over; the longest time one
  ledger upload was refused with `tenant_moving` (`fenced_window_max`) is within the threshold
  plus the ledger's retry pause.
- `replication`: both shards answered, each counted every kind of replication object of an
  online move (publications, subscriptions, slots with the table-sync slots, origins,
  `move_replication` records: `REPLICATION_KINDS`), and none is left.
- `subscriber_kill` (subscriber_kill.sh): the destination's server was killed while the move
  synced (`syncing` or `catching_up`) and came back; the move then cut over or aborted, and the
  catalog places the tenant where that outcome leaves it.
- `slot_over_limit` (slot_over_limit.sh): with the subscriber stalled, the move aborted because
  its slots retained their share of `max_slot_wal_keep_size`, before any slot was `lost` (or
  `unreserved`, the state before it); the slots never retained the whole limit, which is what
  bounds the source's disk. `source_disk_bounded` (`pg_wal` within `max_slot_wal_keep_size` +
  `max_wal_size`) is a sanity check only: on kind `max_wal_size` (1 GB) dominates it. The report
  also gives `pg_wal`'s growth over the samples.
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
# What online.sh's REPLICATION_SQL counts on each shard; a kind missing from a shard's answer was
# not checked there, which fails the verdict like an object left.
REPLICATION_KINDS = ("publication", "subscription", "slot", "origin", "record")
# The shards of the kind cluster, both of which must answer.
SHARDS = ("s0", "s1")
# Kind threshold of an online fence, in seconds. It stays below move.online.max_fence_seconds (5),
# the cap past which a move unfences, or no fence could fail it: on kind, fences that cut over
# took 1.8 to 3.0 s (the lock waits included), so 4 s leaves kind headroom and still catches a
# fence creeping up to the cap. The reference cluster's target is a p99 under 2 s (tasks.md 9.3).
KIND_FENCE_LIMIT_S = 4.0
# Fence attempts that may find the gate lock not granted: with the default
# move.online.max_fence_attempts (3), two failures and a third attempt that fences.
MAX_LOCK_FAILURES = 2
# The ledger's pause between retries of a fenced upload (ledger.py FENCE_PAUSE_S): the client
# sees a fence end up to one pause late.
LEDGER_FENCE_PAUSE_S = 0.5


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
    while it still was in them), the fenced steps seen, the step it left them for, and how it
    ended (`attempt_outcome`)."""
    attempts: list[dict] = []
    current = None
    for row in rows:
        fenced = row["step"] in FENCE_STEPS
        if fenced and current is None:
            current = {"start_ms": row["ms"], "end_ms": None, "ended_in": None, "steps": []}
            attempts.append(current)
        if fenced and row["step"] not in current["steps"]:
            current["steps"].append(row["step"])
        elif not fenced and current is not None:
            current.update(end_ms=row["ms"], ended_in=row["step"])
            current = None
    for attempt in attempts:
        end = attempt["end_ms"]
        attempt["seconds"] = None if end is None else round((end - attempt["start_ms"]) / 1000, 3)
        attempt["outcome"] = attempt_outcome(attempt)
    return attempts


def attempt_outcome(attempt: dict) -> str | None:
    """`cut_over`; `lock_not_granted` (back from `fencing` alone: the gate lock was not granted
    in its waits); `unfenced` (back from a later fenced step: the fence budget ran out, or an
    abort); None while the attempt is still fenced."""
    if attempt["ended_in"] is None:
        return None
    if attempt["ended_in"] in CUT_OVER_STEPS:
        return "cut_over"
    return "lock_not_granted" if attempt["steps"] == ["fencing"] else "unfenced"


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


def client_window(ledger: dict) -> float | None:
    """The longest time one ledger upload was refused with `tenant_moving`: 0 when none was,
    None when the ledger saw fenced answers but recorded no window."""
    if not ledger.get("fenced"):
        return 0.0
    return ledger.get("fenced_window_max")


def online_move(
    status: str,
    exit_code: int,
    rows: list[dict],
    ledger: dict | None,
    limit: float,
    max_lock_failures: int = MAX_LOCK_FAILURES,
) -> dict:
    attempts = fence_attempts(rows)
    # An attempt that never got the gate lock never fenced the tenant (the mover records no
    # fenced time for it either); lock_failures_within_budget bounds those.
    fences = [a for a in attempts if a["outcome"] != "lock_not_granted"]
    durations = [a["seconds"] for a in fences if a["seconds"] is not None]
    outcomes = [a["outcome"] for a in attempts]
    lock_failures = outcomes.count("lock_not_granted")
    fence_p99 = p99(durations)
    ledger = ledger or {}
    first, last = ledger.get("fenced_first"), ledger.get("fenced_last")
    window = client_window(ledger)
    step = status_field(status, "step")
    checks = {
        "exited_0": exit_code == 0,
        "cut_over": step in MOVED_STEPS,
        "online": status_field(status, "mode") == "online",
        "fenced": bool(fences) and len(durations) == len(fences),
        "last_attempt_cut_over": bool(attempts) and outcomes[-1] == "cut_over",
        "fence_p99_within_limit": fence_p99 is not None and fence_p99 <= limit,
        "no_fence_ran_out": "unfenced" not in outcomes,
        "lock_failures_within_budget": lock_failures <= max_lock_failures,
        "client_fence_within_limit": window is not None and window <= limit + LEDGER_FENCE_PAUSE_S,
    }
    return {
        "step": step,
        "exit_code": exit_code,
        "fence_attempts": attempts,
        "fence_p99_s": fence_p99,
        "fence_max_s": max(durations, default=None),
        "fence_limit_s": limit,
        "lock_failures": lock_failures,
        "max_lock_failures": max_lock_failures,
        "client_fence_window_s": window,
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
    counted = {(row[0], row[1]) for row in rows if len(row) == 3}
    shards = sorted({shard for shard, _ in counted})
    uncounted = [f"{shard}:{kind}" for shard in SHARDS for kind in REPLICATION_KINDS if (shard, kind) not in counted]
    unreadable = [row for row in rows if len(row) != 3 or not row[2].strip().isdigit()]
    return {
        "shards": shards,
        "left": left,
        "uncounted": uncounted,
        "unreadable": unreadable,
        "ok": not uncounted and not left and not unreadable,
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
    growth = pg_wal - samples[0].get("pg_wal", 0) if samples else 0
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
        "pg_wal_growth_bytes": growth,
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
