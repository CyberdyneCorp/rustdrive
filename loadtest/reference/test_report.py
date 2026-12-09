"""Tests of the reference run's report: python3 -m unittest discover -s loadtest/reference"""

import contextlib
import io
import json
import tempfile
import unittest
from pathlib import Path

import report

PROFILE = {
    "name": "reference",
    "thresholds": {"listing_p99_ms": 150, "download_mb_per_s": 500, "max_5xx": 0, "max_failed_checks": 0},
}

SCRAPE = """# TYPE rustdrive_download_bytes_total counter
rustdrive_download_bytes_total{interface="api"} %d
rustdrive_download_bytes_total{interface="share"} %d
rustdrive_upload_bytes_total{interface="api"} 999
"""


class NodeRatesTest(unittest.TestCase):
    def test_every_interface_of_a_pod_counts_and_rates_add_up(self):
        before = {"api-a": report.downloaded_bytes(SCRAPE % (100, 0)), "api-b": 0.0}
        after = {"api-a": report.downloaded_bytes(SCRAPE % (100 + 300 * report.MB, 100 * report.MB)), "api-b": 200.0 * report.MB}
        rates = report.node_rates(before, after, 2.0)
        self.assertEqual(rates["nodes"]["api-a"]["mb_per_s"], 200.0)
        self.assertEqual(rates["nodes"]["api-b"]["mb_per_s"], 100.0)
        self.assertEqual(rates["aggregate_mb_per_s"], 300.0)

    def test_a_pod_scraped_once_has_no_rate(self):
        rates = report.node_rates({"api-a": 0.0}, {"api-a-new": 10.0}, 1.0)
        self.assertIsNone(rates["nodes"]["api-a"]["mb_per_s"])
        self.assertIsNone(rates["nodes"]["api-a-new"]["mb_per_s"])
        self.assertEqual(rates["aggregate_mb_per_s"], 0)

    def test_scrape_files_are_read_by_pod_name(self):
        with tempfile.TemporaryDirectory() as tmp:
            Path(tmp, "rustdrive-api-0.prom").write_text(SCRAPE % (5, 7))
            self.assertEqual(report.scrapes(Path(tmp)), {"rustdrive-api-0": 12.0})


def sample(at, **held):
    return {"at": at, "held": held}


class HoldersTest(unittest.TestCase):
    def test_one_holder_and_a_takeover_within_the_limit_pass(self):
        samples = [sample(0, a=1, b=0), sample(5, a=0, b=0), sample(20, a=0, b=1), sample(25, b=1)]
        result = report.holders(samples, 30)
        self.assertEqual((result["most_holders"], result["longest_gap_s"]), (1, 20))
        self.assertTrue(result["ok"])

    def test_two_holders_at_once_fail(self):
        self.assertFalse(report.holders([sample(0, a=1, b=1)], 30)["ok"])

    def test_a_takeover_slower_than_the_limit_fails(self):
        result = report.holders([sample(0, a=1), sample(10, a=0, b=0), sample(31, b=1)], 30)
        self.assertEqual(result["longest_gap_s"], 31)
        self.assertFalse(result["ok"])

    def test_no_samples_fail(self):
        self.assertFalse(report.holders([], 30)["ok"])

    def test_a_run_without_any_holder_fails(self):
        self.assertFalse(report.holders([sample(0, a=0), sample(300, a=0)], 30)["ok"])

    def test_a_sample_with_no_worker_scraped_fails(self):
        result = report.holders([sample(0, a=1), sample(5), sample(10, a=1)], 30)
        self.assertEqual(result["unscraped_samples"], 1)
        self.assertFalse(result["ok"])
        # A run where nothing was ever scraped is not a pass either.
        self.assertFalse(report.holders([sample(0), sample(300)], 30)["ok"])

    def test_a_holder_lost_at_the_end_counts_as_a_gap(self):
        result = report.holders([sample(0, a=1), sample(5, a=0), sample(400, a=0)], 30)
        self.assertEqual(result["longest_gap_s"], 400)
        self.assertFalse(result["ok"])

    def test_a_late_first_holder_counts_as_a_gap(self):
        result = report.holders([sample(0, a=0), sample(40, a=1), sample(45, a=1)], 30)
        self.assertEqual(result["longest_gap_s"], 40)
        self.assertFalse(result["ok"])


class SummaryTest(unittest.TestCase):
    def write(self, out, name, document):
        (out / name).write_text(json.dumps(document))

    def passing_run(self, out):
        self.write(out, "listing.json", {"listing_p99_ms": 120.5, "passed": True})
        self.write(out, "download.json", {"download_mb_per_s": 612.0, "passed": True})
        self.write(out, "resumable.json", {"ok": True, "bytes": 5 * 2**30})
        self.write(out, "chaos-report.json", {"passed": True})
        self.write(out, "holders.json", {"ok": True, "most_holders": 1})
        self.write(out, "playwright.json", {"ok": True})
        (out / "partition.txt").write_text("node-4 2026-12-01T10:00:00Z..10:00:45Z\n")

    def test_a_run_meeting_every_target_passes(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)
            self.passing_run(out)
            result = report.summary(out, PROFILE)
        self.assertTrue(result["passed"])
        self.assertTrue(result["checks"]["web"]["ok"])
        self.assertTrue(result["checks"]["partition"]["ok"])

    def test_a_run_without_the_web_suite_or_the_partition_fails(self):
        for name in ("playwright.json", "partition.txt"):
            with self.subTest(missing=name), tempfile.TemporaryDirectory() as tmp:
                out = Path(tmp)
                self.passing_run(out)
                (out / name).unlink()
                self.assertFalse(report.summary(out, PROFILE)["passed"])

    def test_a_passed_partition_fault_in_the_timeline_counts(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)
            self.passing_run(out)
            (out / "partition.txt").unlink()
            (out / "timeline.jsonl").write_text('{"fault": "partition", "ok": false}\n')
            self.assertFalse(report.summary(out, PROFILE)["checks"]["partition"]["ok"])
            (out / "timeline.jsonl").write_text('{"fault": "api", "ok": true}\n{"fault": "partition", "ok": true}\n')
            self.assertTrue(report.summary(out, PROFILE)["passed"])

    def test_each_missed_target_fails_the_run(self):
        misses = {
            "listing.json": {"listing_p99_ms": 151, "passed": True},
            "download.json": {"download_mb_per_s": 499.9, "passed": True},
            "resumable.json": {"ok": True, "bytes": 2**30},
            "chaos-report.json": {"passed": False},
            "holders.json": {"ok": False, "most_holders": 2},
        }
        for name, document in misses.items():
            with self.subTest(file=name), tempfile.TemporaryDirectory() as tmp:
                out = Path(tmp)
                self.passing_run(out)
                self.write(out, name, document)
                self.assertFalse(report.summary(out, PROFILE)["passed"])

    def test_a_missing_report_fails_and_a_failed_web_run_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)
            self.passing_run(out)
            (out / "download.json").unlink()
            self.assertFalse(report.summary(out, PROFILE)["checks"]["download"]["ok"])
            self.passing_run(out)
            self.write(out, "playwright.json", {"ok": False})
            self.assertFalse(report.summary(out, PROFILE)["passed"])

    def test_main_prints_the_verdict_and_exits_nonzero_on_failure(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)
            self.passing_run(out)
            self.write(out, "chaos-report.json", {"passed": False})
            profile = out / "profile.json"
            profile.write_text(json.dumps(PROFILE))
            printed = io.StringIO()
            with contextlib.redirect_stdout(printed):
                code = report.main(["summary", "--dir", tmp, "--profile", str(profile), "--out", str(out / "report.json")])
            self.assertEqual(code, 1)
            self.assertIn("FAIL chaos run", printed.getvalue())
            self.assertFalse(json.loads((out / "report.json").read_text())["passed"])


if __name__ == "__main__":
    unittest.main()
