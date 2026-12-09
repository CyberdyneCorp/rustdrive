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
