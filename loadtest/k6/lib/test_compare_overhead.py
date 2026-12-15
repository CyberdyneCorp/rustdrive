"""Tests of compare_overhead.py: python3 -m unittest discover -s loadtest/k6/lib -p 'test_*.py'"""

import contextlib
import io
import json
import tempfile
import unittest
from pathlib import Path

import compare_overhead


class CompareOverhead(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.dir = Path(scratch.name)

    def run_with(self, off, on, passed=True):
        """The exit code and the report for runs of these p95s (`None`: not measured)."""
        paths = {"off": [], "on": []}
        for mode, values in (("off", off), ("on", on)):
            for i, value in enumerate(values):
                path = self.dir / f"{mode}-{i}.json"
                path.write_text(json.dumps({"upload_p95_ms": value, "uploads": 9, "passed": passed}))
                paths[mode].append(str(path))
        out = self.dir / "report.json"
        argv = ["--limit-percent", "10", "--out", str(out), "--off", *paths["off"], "--on", *paths["on"]]
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            code = compare_overhead.main(argv)
        return code, json.loads(out.read_text()) if out.exists() else None

    def test_the_medians_are_compared_not_the_outliers(self):
        code, report = self.run_with([100, 101, 500], [105, 900, 104])
        self.assertEqual(code, 0)
        self.assertEqual((report["off_p95_ms"], report["on_p95_ms"]), (101, 105))
        self.assertEqual(report["overhead_percent"], 3.96)

    def test_an_overhead_over_the_limit_fails(self):
        self.assertEqual(self.run_with([100], [110])[0], 0)
        code, report = self.run_with([100], [111])
        self.assertEqual(code, 1)
        self.assertFalse(report["passed"])

    def test_a_run_with_errors_fails_however_fast(self):
        code, report = self.run_with([100], [50], passed=False)
        self.assertEqual(code, 1)
        self.assertEqual(report["failed_runs"], ["off-0.json", "on-0.json"])

    def test_unusable_reports_are_refused(self):
        self.assertEqual(self.run_with([None], [100]), (2, None))
        self.assertEqual(self.run_with([100, 100], [100]), (2, None))


if __name__ == "__main__":
    unittest.main()
