"""Tests of the run's verdicts: python3 -m unittest discover -s loadtest/chaos"""

import contextlib
import io
import json
import tempfile
import unittest
from pathlib import Path

import verdict

LEDGER = {"requests": 1010, "retried": 10, "acknowledged": 999, "final_5xx": 1, "final_network": 0, "final_other": 0}


class BudgetTest(unittest.TestCase):
    def test_retried_attempts_count_neither_as_requests_nor_as_errors(self):
        result = verdict.budget({"requests": 9000, "http_5xx": 8, "checks_failed": 8}, LEDGER, 0.001)
        self.assertEqual((result["requests"], result["errors"], result["excluded_retries"]), (10000, 9, 10))
        self.assertTrue(result["ok"])

    def test_requests_without_an_answer_count_as_failures(self):
        # A force-deleted api pod resets its connections: status 0 in k6 (a failed check) and
        # final_network in the ledger, never a 5xx.
        result = verdict.budget({"requests": 9000, "http_5xx": 0, "checks_failed": 6}, dict(LEDGER, final_5xx=0, final_network=5), 0.001)
        self.assertEqual((result["errors"], result["http_5xx"], result["ledger_network_failures"]), (11, 0, 5))
        self.assertEqual(result["ratio"], 0.0011)
        self.assertFalse(result["ok"])

    def test_a_5xx_failing_its_check_counts_once(self):
        result = verdict.budget({"requests": 9000, "http_5xx": 4, "checks_failed": 4}, dict(LEDGER, final_5xx=0), 0.001)
        self.assertEqual(result["errors"], 4)

    def test_more_than_a_thousandth_fails(self):
        result = verdict.budget({"requests": 9000, "http_5xx": 10}, LEDGER, 0.001)
        self.assertEqual(result["ratio"], 0.0011)
        self.assertFalse(result["ok"])

    def test_the_ledger_alone_is_enough(self):
        self.assertTrue(verdict.budget(None, dict(LEDGER, final_5xx=0), 0.001)["ok"])

    def test_no_requests_fail(self):
        empty = dict(LEDGER, requests=0, retried=0, final_5xx=0)
        self.assertFalse(verdict.budget(None, empty, 0.001)["ok"])


class RestartTest(unittest.TestCase):
    ROLLOUT = {"fault": "rollout-api", "ok": True}
    OUTLASTED = {"fault": "load-outlasted-rollout", "ok": True, "under_load": "true"}
    EVENTS = [ROLLOUT, OUTLASTED]

    def test_a_rolling_restart_without_a_failed_request_passes(self):
        result = verdict.restart({"requests": 5000, "http_5xx": 0, "checks_failed": 0}, self.EVENTS)
        self.assertTrue(result["ok"])
        self.assertEqual(result["failures"], 0)

    def test_a_single_5xx_fails(self):
        self.assertFalse(verdict.restart({"requests": 5000, "http_5xx": 1}, self.EVENTS)["ok"])

    def test_a_dropped_connection_fails(self):
        # A request a stopping pod resets is status 0, never a 5xx: it shows as a failed check.
        result = verdict.restart({"requests": 5000, "http_5xx": 0, "checks_failed": 2}, self.EVENTS)
        self.assertFalse(result["ok"])
        self.assertEqual((result["failed_checks"], result["failures"]), (2, 2))

    def test_the_rollout_must_have_run_and_completed(self):
        load = {"requests": 5000, "http_5xx": 0}
        self.assertFalse(verdict.restart(load, [self.OUTLASTED])["ok"])
        self.assertFalse(verdict.restart(load, [dict(self.ROLLOUT, ok=False), self.OUTLASTED])["ok"])
        self.assertFalse(verdict.restart(load, [{"fault": "kill-api", "ok": True}, self.OUTLASTED])["ok"])

    def test_the_load_must_outlast_the_rollout(self):
        load = {"requests": 5000, "http_5xx": 0}
        self.assertFalse(verdict.restart(load, [self.ROLLOUT])["ok"])
        ended = dict(self.OUTLASTED, ok=False, under_load="false")
        self.assertFalse(verdict.restart(load, [self.ROLLOUT, ended])["ok"])
        skipped = {"fault": "rollout-api", "ok": False, "under_load": "false"}
        self.assertFalse(verdict.restart(load, [skipped])["ok"])

    def test_no_load_fails(self):
        self.assertFalse(verdict.restart(None, self.EVENTS)["ok"])


class TimelineAndAuditTest(unittest.TestCase):
    def test_every_fault_must_have_gone_as_planned(self):
        self.assertTrue(verdict.timeline([{"fault": "kill-api", "ok": True}])["ok"])
        self.assertFalse(verdict.timeline([{"fault": "kill-api", "ok": True}, {"fault": "kill-leader", "ok": False}])["ok"])
        self.assertFalse(verdict.timeline([])["ok"])

    def test_every_tenant_must_verify(self):
        self.assertTrue(verdict.audit([["org-a", "0"], ["org-b", "0"]])["ok"])
        failed = verdict.audit([["org-a", "0"], ["org-b", "1"]])
        self.assertEqual((failed["ok"], failed["failed"]), (False, ["org-b"]))
        self.assertFalse(verdict.audit([])["ok"])

    def test_an_expected_tenant_not_verified_fails(self):
        self.assertTrue(verdict.audit([["org-a", "0"], ["org-b", "0"]], ["org-b"])["ok"])
        missing = verdict.audit([["org-a", "0"]], ["org-b"])
        self.assertEqual((missing["ok"], missing["missing"]), (False, ["org-b"]))
        self.assertFalse(verdict.audit([["org-a"]])["ok"], "a row without its exit code")

    def test_expect_from_the_command_line(self):
        work = Path(tempfile.mkdtemp())
        (work / "audit.tsv").write_text("org-a\t0\norg-b\t0\n")
        args = ["audit", "--results", str(work / "audit.tsv"), "--out", str(work / "a.json")]
        self.assertEqual(verdict.main(args + ["--expect", "org-a", "--expect", "org-b"]), 0)
        self.assertEqual(verdict.main(args + ["--expect", "org-c"]), 1)
        self.assertEqual(json.loads((work / "a.json").read_text())["missing"], ["org-c"])


def probe(sent, status, code=None, took=0.1):
    return {"sent": sent, "answered": sent + took, "status": status, "code": code}


class ShardDownTest(unittest.TestCase):
    """Phase 8: s1 goes down at t=100 and is ready again at t=200."""

    LOAD = {"requests": 10000, "http_5xx": 0, "checks_failed": 0}

    def rows(self, *changes):
        rows = [probe(t, 200) for t in (90, 95, 99.5)]
        rows += [probe(101, 200), probe(102, 503, "shard_unavailable"), probe(150, 503, "shard_unavailable")]
        rows += [probe(199, 503, "unavailable"), probe(205, 503, "shard_unavailable"), probe(212, 200), probe(220, 200)]
        for change in changes:
            change(rows)
        return rows

    def verdict(self, rows, load=None):
        return verdict.shard_down(load or self.LOAD, rows, 100.0, 200.0, 0.001)

    def test_a_shard_noticed_in_time_and_recovered_in_time_passes(self):
        result = self.verdict(self.rows())
        self.assertTrue(result["ok"], result["checks"])
        # Counted from the first probe that failed (sent at 102), not from the kubectl call.
        self.assertEqual((result["stopped_after_s"], result["detected_s"], result["recovered_s"]), (2.0, 0.1, 12.1))

    def test_a_first_request_waiting_out_the_acquire_timeout_passes(self):
        # Run 48552617959: the first probe hit a pod still waiting on the 3 s acquire timeout.
        def slow(rows):
            rows[4] = probe(102, 503, "shard_unavailable", took=3.02)

        result = self.verdict(self.rows(slow))
        self.assertTrue(result["checks"]["detected"])
        self.assertEqual(result["detected_s"], 3.02)

    def test_noticing_the_shard_later_than_3_5_s_fails(self):
        def late(rows):
            rows[4] = probe(102, 503, "shard_unavailable", took=3.6)

        result = self.verdict(self.rows(late))
        self.assertFalse(result["checks"]["detected"])
        self.assertEqual(result["detected_s"], 3.6)

    def test_without_a_failing_probe_the_kubectl_call_is_the_start(self):
        rows = [probe(99, 200), probe(101, 200), probe(250, 200)]
        result = self.verdict(rows)
        self.assertEqual((result["stopped_after_s"], result["detected_s"]), (0.0, None))
        self.assertFalse(result["checks"]["detected"])

    def test_a_denial_or_an_error_while_down_fails(self):
        # Authorization never fails open: a down shard is a 503, never a 404, 403 or 500.
        for status, code in ((404, "not_found"), (403, "forbidden"), (500, "internal"), (0, None)):
            def answer(rows, status=status, code=code):
                rows[5] = probe(150, status, code)

            result = self.verdict(self.rows(answer))
            self.assertFalse(result["checks"]["only_retryable_503s"], status)
            self.assertEqual(result["unexpected_count"], 1)

    def test_a_probe_sent_before_the_fault_that_hangs_fails(self):
        # Sent just before the kubectl call, no answer within the probe's 10 s timeout.
        def hang(rows):
            rows[2] = probe(99.9, 0, took=10.0)

        result = self.verdict(self.rows(hang))
        self.assertFalse(result["checks"]["only_retryable_503s"])
        self.assertEqual(result["unexpected_count"], 1)
        self.assertEqual(result["stopped_after_s"], 0.0)

    def test_a_denial_after_the_shard_is_back_fails(self):
        # A stale or undetermined authorization answer turned into a denial before the first 200.
        def denied(rows):
            rows[-3] = probe(201, 403, "forbidden")

        result = self.verdict(self.rows(denied))
        self.assertFalse(result["checks"]["only_retryable_503s"])
        self.assertTrue(result["checks"]["recovered"])

    def test_a_shard_slow_to_die_fails(self):
        # The first failing probe is sent more than 2 s after the kubectl call: that time
        # would otherwise escape the 3.5 s detection limit.
        def slow(rows):
            rows[3] = probe(101, 200)
            rows[4] = probe(102.5, 200)
            rows.insert(5, probe(103, 503, "shard_unavailable"))

        result = self.verdict(self.rows(slow))
        self.assertEqual(result["stopped_after_s"], 3.0)
        self.assertTrue(result["checks"]["detected"])
        self.assertFalse(result["checks"]["stopped_promptly"])

    def test_recovering_later_than_30_s_fails(self):
        def slow(rows):
            rows[-2] = probe(231, 503, "shard_unavailable")
            rows[-1] = probe(240, 200)

        result = self.verdict(self.rows(slow))
        self.assertFalse(result["checks"]["recovered"])
        self.assertEqual(result["recovered_s"], 40.1)

    def test_ending_on_an_error_fails(self):
        result = self.verdict(self.rows(lambda rows: rows.append(probe(230, 503, "shard_unavailable"))))
        self.assertFalse(result["checks"]["ends_recovered"])

    def test_s0_tenants_over_the_error_budget_fail(self):
        result = self.verdict(self.rows(), {"requests": 10000, "http_5xx": 11, "checks_failed": 11})
        self.assertFalse(result["checks"]["s0_budget"])
        self.assertTrue(result["checks"]["detected"])

    def test_no_probe_fails(self):
        self.assertFalse(self.verdict([])["ok"])


STATUS = """move 01a25d38-b3d9-72c5-8792-b4bcf9c90bb7 of kind-1: s0 -> s1
step: cleanup_pending
started: 2026-12-09 23:52:06.873777 +00:00:00 by cli:ops
fenced at: 2026-12-09 23:52:06.9551 +00:00:00 (until 2026-12-09 23:52:41.045157 +00:00:00 or later)
verification: {"audit_head":{"matches":true}}
source rows kept until: 2026-12-10 23:52:41.04 +00:00:00
"""


class MoveTest(unittest.TestCase):
    def test_a_move_that_cut_over_passes_and_reports_both_fences(self):
        ledger = {"fenced": 12, "fenced_first": 1000.5, "fenced_last": 1031.0}
        result = verdict.move(STATUS, 0, ledger)
        self.assertTrue(result["ok"])
        self.assertEqual((result["step"], result["fenced_s"]), ("cleanup_pending", 34.09))
        self.assertEqual((result["client_fenced_s"], result["fenced_answers"]), (30.5, 12))

    def test_an_aborted_or_failed_move_fails(self):
        self.assertFalse(verdict.move(STATUS.replace("cleanup_pending", "aborted"), 1, None)["ok"])
        self.assertFalse(verdict.move(STATUS, 1, None)["ok"])
        self.assertFalse(verdict.move("", 0, None)["ok"])

    def test_times_in_other_offsets_and_precisions(self):
        self.assertEqual(
            (verdict.status_time("2026-12-09 20:52:06 -03:00:00") - verdict.status_time("2026-12-09 23:52:05.5 +00:00:00")).total_seconds(),
            0.5,
        )

    def test_a_status_before_ten_o_clock_has_an_unpadded_hour(self):
        # move-status prints `5:07:35`, not `05:07:35`: a morning run read no fenced time.
        status = STATUS.replace("23:52:06.9551", "5:07:35.023545").replace("23:52:41.045157", "5:07:41.714417")
        self.assertEqual(verdict.move(status, 0, None)["fenced_s"], 6.691)
        self.assertEqual(verdict.status_time("2026-12-11 9:00:00 +00:00:00").hour, 9)


class ReportTest(unittest.TestCase):
    def run_report(self, parts: dict, missing: str | None = None):
        work = Path(tempfile.mkdtemp())
        args = ["report", "--out", str(work / "report.json")]
        for name, part in parts.items():
            (work / f"{name}.json").write_text(json.dumps(part))
            args.append(f"{name}={work / name}.json")
        if missing:
            args.append(f"{missing}={work / 'absent.json'}")
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            status = verdict.main(args)
        return status, json.loads((work / "report.json").read_text()), out.getvalue()

    def test_the_run_passes_when_every_check_passes(self):
        status, document, text = self.run_report({"ledger": {"ok": True}, "audit": {"ok": True}})
        self.assertEqual((status, document["passed"]), (0, True))
        self.assertIn("chaos run: PASSED", text)

    def test_one_failed_check_fails_the_run(self):
        status, document, text = self.run_report({"ledger": {"ok": True}, "webhooks": {"ok": False}})
        self.assertEqual((status, document["passed"]), (1, False))
        self.assertIn("FAIL webhooks", text)

    def test_a_missing_verdict_is_a_failure(self):
        status, document, _ = self.run_report({"ledger": {"ok": True}}, missing="budget")
        self.assertEqual(status, 1)
        self.assertFalse(document["checks"]["budget"]["ok"])


if __name__ == "__main__":
    unittest.main()
