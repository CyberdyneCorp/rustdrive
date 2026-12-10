"""Tests of the shard_down probe against the stub server: python3 -m unittest discover -s loadtest/chaos"""

import json
import tempfile
import unittest
from pathlib import Path

import probe
import stub_server
from common import Api, Response


class ProbeTest(unittest.TestCase):
    def setUp(self):
        self.server, self.state, self.url = stub_server.serve()
        self.api = Api([self.url], "token", timeout=5)
        self.out = Path(tempfile.mkdtemp()) / "probe.jsonl"

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()

    def run_probe(self, count):
        calls = iter(range(count + 1))
        ticks = iter(range(100))
        probe.run(self.api, self.out, lambda: next(calls) >= count, 0, lambda _: None, lambda: float(next(ticks)))
        return [json.loads(line) for line in self.out.read_text().splitlines()]

    def test_each_answer_is_a_line_with_its_times_status_and_code(self):
        self.state.fail = [(503, "shard_unavailable"), 0]
        rows = self.run_probe(3)
        self.assertEqual([(r["status"], r["code"]) for r in rows], [(503, "shard_unavailable"), (0, None), (200, None)])
        self.assertEqual([(r["sent"], r["answered"]) for r in rows], [(0.0, 1.0), (2.0, 3.0), (4.0, 5.0)])
        self.assertEqual(self.state.requests, [("GET", "/v1/drives")] * 3)

    def test_problem_code_reads_problems_only(self):
        self.assertEqual(probe.problem_code(Response(503, b'{"code": "unavailable"}')), "unavailable")
        self.assertIsNone(probe.problem_code(Response(200, b'{"code": "x"}')))
        self.assertIsNone(probe.problem_code(Response(502, b"<html>bad gateway</html>")))
        self.assertIsNone(probe.problem_code(Response(503, b"[1]")))
        self.assertIsNone(probe.problem_code(Response(0)))


if __name__ == "__main__":
    unittest.main()
