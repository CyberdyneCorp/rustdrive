"""Tests of merge_summaries.py: python3 -m unittest discover -s loadtest/k6/lib -p 'test_*.py'"""

from __future__ import annotations

import io
import json
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

import merge_summaries

PROFILE = {
    "name": "kind",
    "thresholds": {
        "listing_p99_ms": 400,
        "download_mb_per_s": 60,
        "max_5xx": 0,
        "max_failed_checks": 0,
    },
}
DOWNLOAD_TARGETS = ("download_mb_per_s", "max_5xx", "max_failed_checks")


def report(scenario="download", duration=100.0, download_bytes=0, p99=None, **counts):
    values = {
        "scenario": scenario,
        "profile": "kind",
        "parts": 3,
        "duration_s": duration,
        "requests": counts.get("requests", 10),
        "http_5xx": counts.get("http_5xx", 0),
        "checks_failed": counts.get("checks_failed", 0),
        "listing_pages": counts.get("listing_pages", 0),
        "listing_p99_ms": p99,
        "download_bytes": download_bytes,
        "download_mb_per_s": download_bytes / 1e6 / duration,
        "uploads": 0,
    }
    targets = counts.get("targets", DOWNLOAD_TARGETS)
    values["thresholds"] = {t: {"limit": 0, "value": 0, "ok": True} for t in targets}
    return values


class MergeTest(unittest.TestCase):
    def test_download_bytes_add_up_over_the_longest_run(self):
        # Three pods at 25 MB/s each: none meets 60 MB/s alone, together they do (75 MB/s).
        merged = merge_summaries.merge(
            [report(duration=d, download_bytes=2.5e9) for d in (99.0, 100.0, 98.5)],
            PROFILE,
        )
        self.assertEqual(merged["parts"], 3)
        self.assertEqual(merged["duration_s"], 100.0)
        self.assertEqual(merged["download_bytes"], 7.5e9)
        self.assertEqual(merged["download_mb_per_s"], 75.0)
        self.assertEqual(merged["requests"], 30)
        self.assertTrue(merged["thresholds"]["download_mb_per_s"]["ok"])
        self.assertTrue(merged["passed"])

    def test_aggregate_rate_below_the_target_fails(self):
        merged = merge_summaries.merge(
            [report(download_bytes=2e9), report(download_bytes=2e9)], PROFILE
        )
        self.assertEqual(merged["download_mb_per_s"], 40.0)
        self.assertEqual(
            merged["thresholds"]["download_mb_per_s"], {"limit": 60, "value": 40.0, "ok": False}
        )
        self.assertFalse(merged["passed"])

    def test_listing_p99_is_the_highest_and_5xx_are_summed(self):
        targets = ("listing_p99_ms", "max_5xx")
        merged = merge_summaries.merge(
            [
                report("listing", p99=120.0, http_5xx=0, targets=targets),
                report("listing", p99=410.5, http_5xx=1, targets=targets),
                report("listing", p99=None, targets=targets),
            ],
            PROFILE,
        )
        self.assertEqual(merged["listing_p99_ms"], 410.5)
        self.assertEqual(merged["http_5xx"], 1)
        self.assertEqual(list(merged["thresholds"]), ["listing_p99_ms", "max_5xx"])
        self.assertFalse(merged["thresholds"]["listing_p99_ms"]["ok"])
        self.assertFalse(merged["thresholds"]["max_5xx"]["ok"])

    def test_no_listing_measured_fails_the_listing_target(self):
        merged = merge_summaries.merge(
            [report("listing", p99=None, targets=("listing_p99_ms",))], PROFILE
        )
        self.assertIsNone(merged["listing_p99_ms"])
        self.assertFalse(merged["passed"])

    def test_reports_of_different_scenarios_are_refused(self):
        with self.assertRaises(merge_summaries.MergeError):
            merge_summaries.merge([report("listing"), report("download")], PROFILE)

    def test_main_exit_codes(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "kind.json").write_text(json.dumps(PROFILE))
            (root / "good.json").write_text(json.dumps(report(download_bytes=7e9)))
            (root / "slow.json").write_text(json.dumps(report(download_bytes=1e9)))
            (root / "bad.json").write_text("{")
            thresholds = ["--thresholds", str(root / "kind.json")]
            self.assertEqual(self.run_main(thresholds + [str(root / "good.json")]), 0)
            self.assertEqual(self.run_main(thresholds + [str(root / "slow.json")]), 1)
            self.assertEqual(self.run_main(thresholds + [str(root / "bad.json")]), 2)
            self.assertEqual(self.run_main(thresholds + [str(root / "missing.json")]), 2)

    @staticmethod
    def run_main(argv):
        with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
            return merge_summaries.main(argv)


if __name__ == "__main__":
    unittest.main()
