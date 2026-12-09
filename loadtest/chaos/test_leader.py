"""Tests of the singleton-holder lookup: python3 -m unittest discover -s loadtest/chaos"""

import contextlib
import io
import tempfile
import unittest
from pathlib import Path

import leader

METRICS = """# TYPE rustdrive_singleton_held gauge
rustdrive_singleton_held{task="trash.purge"} 1
rustdrive_singleton_held{node="w1",task="audit.writer"} {value}
"""
PODS = [["rustdrive-worker-a", "10.244.1.7"], ["rustdrive-worker-b", "10.244.2.9"]]


class LockKeyTest(unittest.TestCase):
    def test_lock_key_is_31_bits_of_fnv_1a(self):
        # FNV-1a 32-bit test vectors: "" = 0x811c9dc5, "a" = 0xe40c292c.
        self.assertEqual(leader.lock_key(""), 0x811C9DC5 & 0x7FFFFFFF)
        self.assertEqual(leader.lock_key("a"), 0xE40C292C & 0x7FFFFFFF)
        self.assertGreaterEqual(leader.lock_key("audit.writer"), 0)

    def test_the_query_names_the_namespace_and_the_key(self):
        sql = leader.holder_sql("audit.writer")
        self.assertIn(f"l.classid::int8 = {0x52440001}", sql)
        self.assertIn(f"l.objid::int8 = {leader.lock_key('audit.writer')}", sql)
        self.assertIn("l.objsubid = 2", sql)

    def test_the_waiting_block_samples_every_10_ms_for_the_given_seconds(self):
        block = leader.wait_sql("audit.writer", 120)
        self.assertIn("FOR i IN 1..12000 LOOP", block)
        self.assertIn("pg_stat_clear_snapshot()", block)
        self.assertIn(f"l.objid::int8 = {leader.lock_key('audit.writer')}", block)

    def test_holder_rows_come_from_notices_or_tab_separated_rows(self):
        notice = "NOTICE:  chaos-holder|10.244.1.7|rustdrive\n"
        self.assertEqual(leader.parse_locks(notice), [["10.244.1.7", "rustdrive"]])
        self.assertEqual(leader.parse_locks("10.244.1.7\trustdrive\n"), [["10.244.1.7", "rustdrive"]])
        self.assertEqual(leader.parse_locks("DO\n"), [])


class PickTest(unittest.TestCase):
    def test_the_metric_names_the_holder(self):
        pages = {"rustdrive-worker-a": METRICS.replace("{value}", "0"), "rustdrive-worker-b": METRICS.replace("{value}", "1")}
        self.assertEqual(leader.pick_by_metrics(pages, "audit.writer"), "rustdrive-worker-b")

    def test_no_held_metric_names_nobody(self):
        pages = {"rustdrive-worker-a": METRICS.replace("{value}", "0"), "rustdrive-worker-b": "up 1\n"}
        self.assertIsNone(leader.pick_by_metrics(pages, "audit.writer"))

    def test_a_lock_row_matches_by_application_name_first(self):
        rows = [["127.0.0.1", "rustdrive-worker-b"]]
        self.assertEqual(leader.pick_by_locks(rows, PODS), "rustdrive-worker-b")

    def test_a_lock_row_matches_a_pod_ip(self):
        rows = [["10.244.1.7", "rustdrive"]]
        self.assertEqual(leader.pick_by_locks(rows, PODS), "rustdrive-worker-a")

    def test_a_lock_held_outside_the_pods_names_nobody(self):
        self.assertIsNone(leader.pick_by_locks([["10.0.0.1", "psql"]], PODS))
        self.assertIsNone(leader.pick_by_locks([], PODS))


class CommandTest(unittest.TestCase):
    def run_pick(self, locks: str, metrics: dict | None = None):
        work = Path(tempfile.mkdtemp())
        (work / "pods.tsv").write_text("\n".join("\t".join(pod) for pod in PODS) + "\n")
        (work / "locks.tsv").write_text(locks)
        args = ["pick", "--pods", str(work / "pods.tsv"), "--locks", str(work / "locks.tsv")]
        if metrics is not None:
            (work / "metrics").mkdir()
            for pod, text in metrics.items():
                (work / "metrics" / f"{pod}.prom").write_text(text)
            args += ["--metrics", str(work / "metrics")]
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            status = leader.main(args)
        return status, out.getvalue().strip()

    def test_pick_prints_the_holder(self):
        self.assertEqual(self.run_pick("10.244.2.9\trustdrive\n"), (0, "rustdrive-worker-b"))
        self.assertEqual(self.run_pick("NOTICE:  chaos-holder|10.244.1.7|x\n"), (0, "rustdrive-worker-a"))

    def test_pick_prefers_the_metric(self):
        metrics = {"rustdrive-worker-a": METRICS.replace("{value}", "1")}
        self.assertEqual(self.run_pick("10.244.2.9\trustdrive\n", metrics), (0, "rustdrive-worker-a"))

    def test_pick_without_a_holder_exits_3(self):
        self.assertEqual(self.run_pick(""), (leader.NOT_HELD, ""))


if __name__ == "__main__":
    unittest.main()
