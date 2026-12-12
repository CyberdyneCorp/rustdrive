"""Tests of the phase-9 verdicts: python3 -m unittest discover -s loadtest/chaos"""

import contextlib
import io
import json
import tempfile
import unittest
from pathlib import Path

import verdict
import verdict_online as online

STATUS = """move 01a25d38-b3d9-72c5-8792-b4bcf9c90bb7 of kind-1: s0 -> s1
mode: online (verify incremental)
step: cleanup_pending
fence attempts: 1
"""

# A move whose first fence attempt did not get the gate lock and whose second cut over.
TIMELINE = [
    "1000\tpreparing\tcli:1:a\t0",
    "1500\tsyncing\t\t0",
    "3000\tcatching_up\t\t0",
    "9000\tquiescing\tcli:1:a\t0",
    "9100\tfencing\tcli:1:a\t0",
    "10700\tcatching_up\t\t1",
    "20000\tquiescing\tcli:1:a\t1",
    "20050\tfencing\tcli:1:a\t2",
    "20200\tfinal_sync\tcli:1:a\t2",
    "20500\tverifying\tcli:1:a\t2",
    "20900\tcutting_over\tcli:1:a\t2",
    "21250\tpost_verifying\tcli:1:a\t2",
    "23000\tcleanup_pending\t\t2",
]


def rows(lines=None):
    return online.parse_timeline(lines if lines is not None else TIMELINE)


# A first attempt that unfenced: the fence budget ran out in `draining`.
CAP_OUT = TIMELINE[:5] + ["9300\tdraining\tcli:1:a\t1", "14200\tcatching_up\t\t1"] + TIMELINE[6:]
LEDGER = {"fenced": 3, "fenced_first": 10.0, "fenced_last": 11.5, "fenced_window_max": 2.0}


def lock_failures(n):
    """A timeline whose first n attempts did not get the gate lock, then one that cut over."""
    failed = []
    for i in range(n):
        start = 4000 + i * 3000
        failed += [f"{start}\tfencing\tcli:1:a\t{i}", f"{start + 1500}\tcatching_up\t\t{i + 1}"]
    return TIMELINE[:3] + failed + TIMELINE[6:]


class FenceAttemptsTest(unittest.TestCase):
    def test_each_attempt_runs_from_fencing_to_leaving_the_fenced_steps(self):
        attempts = online.fence_attempts(rows())
        self.assertEqual([a["seconds"] for a in attempts], [1.6, 1.2])
        self.assertEqual([a["ended_in"] for a in attempts], ["catching_up", "post_verifying"])
        self.assertEqual([a["outcome"] for a in attempts], ["lock_not_granted", "cut_over"])

    def test_an_attempt_back_from_a_later_fenced_step_unfenced(self):
        attempts = online.fence_attempts(rows(CAP_OUT))
        self.assertEqual([a["outcome"] for a in attempts], ["unfenced", "cut_over"])
        self.assertEqual((attempts[0]["steps"], attempts[0]["seconds"]), (["fencing", "draining"], 5.1))

    def test_an_attempt_still_fenced_has_no_duration(self):
        attempts = online.fence_attempts(rows(TIMELINE[:5]))
        self.assertEqual((attempts[0]["seconds"], attempts[0]["ended_in"], attempts[0]["outcome"]), (None, None, None))

    def test_malformed_lines_are_skipped(self):
        self.assertEqual(len(rows(["", "error: no connection", "12\tfencing"])), 1)

    def test_p99_is_the_nearest_rank(self):
        self.assertEqual(online.p99([1.0, 3.0, 2.0]), 3.0)
        self.assertEqual(online.p99([float(n) for n in range(1, 201)]), 198.0)
        self.assertIsNone(online.p99([]))


class OnlineMoveTest(unittest.TestCase):
    def test_a_move_that_cut_over_within_the_limit_passes(self):
        result = online.online_move(STATUS, 0, rows(), LEDGER, online.KIND_FENCE_LIMIT_S)
        self.assertTrue(result["ok"], result["checks"])
        # The attempt that never got the lock never fenced: only the fence that cut over counts.
        self.assertEqual((result["fence_p99_s"], result["fence_max_s"], result["client_fenced_s"]), (1.2, 1.2, 1.5))
        self.assertEqual((result["lock_failures"], result["client_fence_window_s"]), (1, 2.0))

    def test_the_kind_threshold_is_below_the_fence_cap(self):
        # move.online.max_fence_seconds (5) unfences a move: a threshold at the cap never fails.
        self.assertLess(online.KIND_FENCE_LIMIT_S, 5.0)

    def test_a_fence_over_the_kind_threshold_fails(self):
        result = online.online_move(STATUS, 0, rows(), LEDGER, 1.0)
        self.assertFalse(result["checks"]["fence_p99_within_limit"])
        self.assertFalse(result["ok"])

    def test_a_fence_that_ran_out_of_its_budget_fails(self):
        result = online.online_move(STATUS, 0, rows(CAP_OUT), LEDGER, 10)
        self.assertFalse(result["checks"]["no_fence_ran_out"])
        self.assertEqual(result["lock_failures"], 0)
        self.assertFalse(result["ok"])

    def test_more_lock_failures_than_the_default_budget_allows_fail(self):
        within = online.online_move(STATUS, 0, rows(lock_failures(2)), LEDGER, 10)
        self.assertTrue(within["ok"], within["checks"])
        starved = online.online_move(STATUS, 0, rows(lock_failures(3)), LEDGER, 10)
        self.assertEqual(starved["lock_failures"], 3)
        self.assertFalse(starved["checks"]["lock_failures_within_budget"])
        self.assertTrue(online.online_move(STATUS, 0, rows(lock_failures(3)), LEDGER, 10, max_lock_failures=3)["ok"])

    def test_a_move_starved_of_the_lock_until_it_aborted_never_fenced(self):
        # As a kind run: every attempt lock_not_granted, the last one's abort taking 7 s.
        starved = lock_failures(3)[:-7] + ["30000\tfencing\tcli:1:a\t3", "37000\taborted\t\t3"]
        result = online.online_move(STATUS.replace("cleanup_pending", "aborted"), 1, rows(starved), LEDGER, 10)
        self.assertEqual((result["lock_failures"], result["fence_p99_s"]), (4, None))
        self.assertFalse(result["checks"]["fenced"])
        self.assertFalse(result["checks"]["lock_failures_within_budget"])

    def test_the_client_fence_window_is_bounded(self):
        limit = online.KIND_FENCE_LIMIT_S
        longest = dict(LEDGER, fenced_window_max=limit + online.LEDGER_FENCE_PAUSE_S + 0.1)
        self.assertFalse(online.online_move(STATUS, 0, rows(), longest, limit)["checks"]["client_fence_within_limit"])
        unrecorded = {"fenced": 3, "fenced_first": 10.0, "fenced_last": 11.5}
        self.assertFalse(online.online_move(STATUS, 0, rows(), unrecorded, limit)["checks"]["client_fence_within_limit"])
        never_fenced = online.online_move(STATUS, 0, rows(), {"fenced": 0}, limit)
        self.assertTrue(never_fenced["checks"]["client_fence_within_limit"])
        self.assertEqual(never_fenced["client_fence_window_s"], 0.0)

    def test_a_fenced_move_fails(self):
        result = online.online_move(STATUS.replace("mode: online", "mode: fenced"), 0, rows(), None, 10)
        self.assertFalse(result["checks"]["online"])

    def test_no_fence_or_no_cut_over_fails(self):
        self.assertFalse(online.online_move(STATUS, 0, rows(TIMELINE[:3]), None, 10)["checks"]["fenced"])
        unfenced = online.online_move(STATUS, 0, rows(TIMELINE[:7]), None, 10)
        self.assertFalse(unfenced["checks"]["last_attempt_cut_over"])
        self.assertFalse(online.online_move(STATUS, 1, rows(), None, 10)["checks"]["exited_0"])
        aborted = online.online_move(STATUS.replace("cleanup_pending", "aborted"), 0, rows(), None, 10)
        self.assertFalse(aborted["checks"]["cut_over"])


class ReplicationTest(unittest.TestCase):
    CLEAN = [[shard, kind, "0"] for shard in ("s0", "s1") for kind in online.REPLICATION_KINDS]

    def test_no_object_on_either_shard_passes(self):
        self.assertTrue(online.replication(self.CLEAN)["ok"])

    def test_an_object_left_fails_and_is_named(self):
        result = online.replication(self.CLEAN + [["s0", "slot", "2"]])
        self.assertFalse(result["ok"])
        self.assertEqual(result["left"], [{"shard": "s0", "kind": "slot", "count": 2}])

    def test_an_unreachable_shard_or_one_shard_alone_fails(self):
        self.assertFalse(online.replication(self.CLEAN[:5])["ok"])
        self.assertFalse(online.replication(self.CLEAN + [["s1", "unreachable", "x"]])["ok"])
        self.assertFalse(online.replication([])["ok"])

    def test_a_kind_not_counted_on_a_shard_fails_and_is_named(self):
        for kind in online.REPLICATION_KINDS:
            rows = [row for row in self.CLEAN if row != ["s1", kind, "0"]]
            result = online.replication(rows)
            self.assertFalse(result["ok"], kind)
            self.assertEqual(result["uncounted"], [f"s1:{kind}"])


FINAL_MOVED = {"step": "cleanup_pending", "from": "s0", "to": "s1", "shard": "s1", "error": ""}
FINAL_ABORTED = {"step": "aborted", "from": "s0", "to": "s1", "shard": "s0", "error": "x"}


class SubscriberKillTest(unittest.TestCase):
    def test_a_kill_mid_sync_then_a_cut_over_or_an_abort_passes(self):
        kill = {"killed_in": "syncing", "back": True}
        self.assertTrue(online.subscriber_kill(kill, FINAL_MOVED)["ok"])
        self.assertTrue(online.subscriber_kill(dict(kill, killed_in="catching_up"), FINAL_ABORTED)["ok"])

    def test_a_kill_outside_the_sync_or_a_server_not_back_fails(self):
        self.assertFalse(online.subscriber_kill({"killed_in": "none", "back": False}, FINAL_MOVED)["ok"])
        self.assertFalse(online.subscriber_kill({"killed_in": "syncing", "back": False}, FINAL_MOVED)["ok"])

    def test_an_unrested_move_or_a_wrong_placement_fails(self):
        kill = {"killed_in": "syncing", "back": True}
        self.assertFalse(online.subscriber_kill(kill, dict(FINAL_MOVED, step="catching_up"))["ok"])
        self.assertFalse(online.subscriber_kill(kill, dict(FINAL_MOVED, shard="s0"))["ok"])
        self.assertFalse(online.subscriber_kill(kill, dict(FINAL_ABORTED, shard="s1"))["ok"])


MIB = 1 << 20
LIMITS = {"keep_bytes": 256 * MIB, "max_wal_bytes": 1024 * MIB}
SLOT_FINAL = {
    "step": "aborted", "from": "s1", "to": "s0", "shard": "s1",
    "error": "the move's slots retain 140000000 bytes of WAL, at least move.online.max_retained_wal_fraction (0.5)",
}


def samples(*retained, status="reserved"):
    return [{"retained": r, "statuses": [status], "pg_wal": 900 * MIB} for r in retained]


class SlotOverLimitTest(unittest.TestCase):
    def test_an_abort_for_retained_wal_before_the_limit_passes(self):
        result = online.slot_over_limit(samples(10 * MIB, 90 * MIB, 140 * MIB), SLOT_FINAL, LIMITS)
        self.assertTrue(result["ok"], result["checks"])
        self.assertEqual(result["peak_retained_bytes"], 140 * MIB)
        self.assertEqual(result["pg_wal_growth_bytes"], 0)

    def test_pg_wal_growth_is_reported_from_the_first_sample(self):
        grown = [dict(s, pg_wal=(900 + 64 * i) * MIB) for i, s in enumerate(samples(10 * MIB, 90 * MIB))]
        self.assertEqual(online.slot_over_limit(grown, SLOT_FINAL, LIMITS)["pg_wal_growth_bytes"], 64 * MIB)

    def test_a_lost_or_unreserved_slot_fails(self):
        for state in ("lost", "unreserved"):
            result = online.slot_over_limit(samples(10 * MIB, status=state), SLOT_FINAL, LIMITS)
            self.assertFalse(result["checks"]["never_lost"], state)

    def test_retaining_the_whole_limit_or_an_unbounded_pg_wal_fails(self):
        self.assertFalse(online.slot_over_limit(samples(256 * MIB), SLOT_FINAL, LIMITS)["checks"]["retained_below_limit"])
        big = [dict(s, pg_wal=2048 * MIB) for s in samples(10 * MIB)]
        self.assertFalse(online.slot_over_limit(big, SLOT_FINAL, LIMITS)["checks"]["source_disk_bounded"])

    def test_another_abort_reason_or_no_abort_fails(self):
        other = dict(SLOT_FINAL, error="operator abort")
        self.assertFalse(online.slot_over_limit(samples(10 * MIB), other, LIMITS)["checks"]["aborted_for_retained_wal"])
        moved = dict(SLOT_FINAL, step="cleanup_pending", shard="s0")
        result = online.slot_over_limit(samples(10 * MIB), moved, LIMITS)
        self.assertFalse(result["checks"]["aborted"])
        self.assertFalse(result["checks"]["placed_on_source"])

    def test_no_sample_fails(self):
        self.assertFalse(online.slot_over_limit([], SLOT_FINAL, LIMITS)["ok"])


def kill(step, owner="w-1:7:1", by="w-2:9:1", **extra):
    return dict({"killed_in": step, "owner": owner, "killed": True, "resumed": True, "resumed_by": by}, **extra)


class MoverKillTest(unittest.TestCase):
    TARGETS = ["syncing", "fencing", "cutting_over"]

    def test_a_kill_in_every_step_each_resumed_then_a_cut_over_passes(self):
        result = online.mover_kill([kill(step) for step in self.TARGETS], self.TARGETS, FINAL_MOVED)
        self.assertTrue(result["ok"], result["checks"])

    def test_a_missed_step_fails_and_is_named(self):
        result = online.mover_kill([kill("syncing"), kill("fencing")], self.TARGETS, FINAL_MOVED)
        self.assertEqual(result["missed"], ["cutting_over"])
        self.assertFalse(result["ok"])

    def test_a_kill_not_resumed_by_another_node_fails(self):
        for bad in (kill("fencing", resumed=False), kill("fencing", by="w-1:7:1"), kill("fencing", killed=False)):
            kills = [kill("syncing"), bad, kill("cutting_over")]
            self.assertFalse(online.mover_kill(kills, self.TARGETS, FINAL_MOVED)["checks"]["resumed_by_another_node"])

    def test_a_move_that_did_not_cut_over_fails(self):
        kills = [kill(step) for step in self.TARGETS]
        self.assertFalse(online.mover_kill(kills, self.TARGETS, FINAL_ABORTED)["ok"])


class CommandLineTest(unittest.TestCase):
    """The subcommands read the files the scripts write; a missing input fails its verdict."""

    def run_verdict(self, args):
        with contextlib.redirect_stdout(io.StringIO()):
            return verdict.main(args)

    def test_online_move_from_files(self):
        work = Path(tempfile.mkdtemp())
        (work / "status.txt").write_text(STATUS)
        (work / "steps.tsv").write_text("\n".join(TIMELINE) + "\n")
        args = ["online-move", "--status", str(work / "status.txt"), "--exit-code", "0",
                "--timeline", str(work / "steps.tsv"), "--fence-limit", "6", "--out", str(work / "o.json")]
        self.assertEqual(self.run_verdict(args), 0)
        self.assertEqual(json.loads((work / "o.json").read_text())["fence_p99_s"], 1.2)
        self.assertEqual(self.run_verdict(args + ["--max-lock-failures", "0"]), 1)
        self.assertEqual(self.run_verdict(args[:-4] + ["--out", str(work / "d.json")]), 0)
        self.assertEqual(json.loads((work / "d.json").read_text())["fence_limit_s"], online.KIND_FENCE_LIMIT_S)
        missing = ["online-move", "--status", str(work / "absent"), "--exit-code", "0",
                   "--timeline", str(work / "absent"), "--out", str(work / "m.json")]
        self.assertEqual(self.run_verdict(missing), 1)

    def test_replication_and_mover_kill_from_files(self):
        work = Path(tempfile.mkdtemp())
        clean = "".join(f"{shard}\t{kind}\t0\n" for shard in ("s0", "s1") for kind in online.REPLICATION_KINDS)
        (work / "objects.tsv").write_text(clean)
        self.assertEqual(self.run_verdict(["replication", "--objects", str(work / "objects.tsv"), "--out", "-"]), 0)
        (work / "slots.tsv").write_text("s0\tslot\t0\ns1\tslot\t0\n")
        self.assertEqual(self.run_verdict(["replication", "--objects", str(work / "slots.tsv"), "--out", "-"]), 1)
        (work / "kills.jsonl").write_text(json.dumps(kill("syncing")) + "\n")
        (work / "final.json").write_text(json.dumps(FINAL_MOVED))
        args = ["mover-kill", "--kills", str(work / "kills.jsonl"), "--steps", "syncing",
                "--final", str(work / "final.json"), "--out", "-"]
        self.assertEqual(self.run_verdict(args), 0)
        args[4] = "syncing fencing"
        self.assertEqual(self.run_verdict(args), 1)

    def test_subscriber_kill_and_slot_over_limit_without_inputs_fail(self):
        work = Path(tempfile.mkdtemp())
        absent = str(work / "absent")
        self.assertEqual(self.run_verdict(["subscriber-kill", "--kill", absent, "--final", absent, "--out", "-"]), 1)
        args = ["slot-over-limit", "--samples", absent, "--final", absent, "--limits", absent, "--out", "-"]
        self.assertEqual(self.run_verdict(args), 1)


if __name__ == "__main__":
    unittest.main()
