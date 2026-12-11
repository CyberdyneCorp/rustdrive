"""Tests of the upload ledger against the stub server: python3 -m unittest discover -s loadtest/chaos"""

import argparse
import hashlib
import json
import tempfile
import unittest
from pathlib import Path

import ledger
import stub_server
from common import Api, Response, with_retries


def no_sleep(_seconds):
    pass


class LedgerTest(unittest.TestCase):
    def setUp(self):
        self.server, self.state, self.url = stub_server.serve()
        self.api = Api([self.url], "token", timeout=5)
        self.work = Path(tempfile.mkdtemp())

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()

    def upload_args(self):
        return argparse.Namespace(
            folder="folder",
            ledger=str(self.work / "ledger.jsonl"),
            stats=str(self.work / "stats.json"),
            size_kib=1,
            pause_ms=0,
        )

    def run_uploads(self, count):
        calls = iter(range(count + 1))
        return ledger.run_uploads(self.api, self.upload_args(), lambda: next(calls) >= count, no_sleep)

    def entries(self):
        return [json.loads(line) for line in (self.work / "ledger.jsonl").read_text().splitlines()]

    def test_every_acknowledged_upload_is_recorded_with_its_digest(self):
        stats = self.run_uploads(3)
        self.assertEqual((stats.requests, stats.retried, stats.acknowledged), (3, 0, 3))
        for entry in self.entries():
            stored = self.state.files[entry["fileId"]]
            self.assertEqual(entry["sha256"], hashlib.sha256(stored).hexdigest())
            self.assertEqual(entry["size"], 1024)
        self.assertEqual(json.loads((self.work / "stats.json").read_text())["acknowledged"], 3)

    def test_a_retried_upload_uses_a_new_name_and_counts_its_retries_apart(self):
        self.state.fail = [503, 0]
        stats = self.run_uploads(1)
        self.assertEqual((stats.requests, stats.retried, stats.acknowledged, stats.final_5xx), (3, 2, 1, 0))
        names = [path for method, path in self.state.requests if method == "POST"]
        self.assertEqual(len(set(names)), 3)
        self.assertTrue(self.entries()[0]["name"].endswith("-a3.bin"))

    def test_an_upload_failing_every_attempt_is_a_final_error_and_not_in_the_ledger(self):
        self.state.fail = [500] * ledger.UPLOAD_ATTEMPTS
        stats = self.run_uploads(1)
        self.assertEqual((stats.acknowledged, stats.final_5xx), (0, 1))
        self.assertEqual(stats.retried, ledger.UPLOAD_ATTEMPTS - 1)
        self.assertEqual(self.entries(), [])

    def test_a_fenced_upload_is_retried_past_the_attempts_and_counted_as_fenced(self):
        # Phase 8: a move fences the tenant; its 503 `tenant_moving` is a retry, not a loss.
        self.state.fail = [(503, "tenant_moving")] * (ledger.UPLOAD_ATTEMPTS + 2) + [503]
        stats = self.run_uploads(1)
        self.assertEqual((stats.acknowledged, stats.final_5xx), (1, 0))
        self.assertEqual(stats.fenced, ledger.UPLOAD_ATTEMPTS + 2)
        self.assertEqual(stats.retried, ledger.UPLOAD_ATTEMPTS + 3)
        self.assertLessEqual(stats.fenced_first, stats.fenced_last)
        self.assertTrue(self.entries()[0]["name"].endswith(f"-a{ledger.UPLOAD_ATTEMPTS + 4}.bin"))

    def test_a_fence_longer_than_the_wait_is_a_final_5xx(self):
        times = iter(range(0, 1000, 100))
        self.state.fail = [(503, "tenant_moving")] * 10
        upload = ledger.upload_one(self.api, "folder", "base", b"x", no_sleep, lambda: float(next(times)))
        self.assertEqual(len(upload.fenced_at), 5)  # 0 .. 400 s: past FENCE_WAIT_S
        self.assertTrue(ledger.fenced(upload.answers[-1]))
        stats = ledger.Stats()
        stats.record(upload.answers, upload.fenced_at)
        self.assertEqual((stats.final_5xx, stats.fenced), (1, 5))

    def test_the_fenced_window_runs_from_the_first_fenced_answer_to_the_accepting_one(self):
        # Phase 9: the per-upload window bounds one online fence as the client saw it.
        times = iter([10.0, 10.5, 11.0, 12.25])
        self.state.fail = [(503, "tenant_moving")] * 3
        upload = ledger.upload_one(self.api, "folder", "base", b"x", no_sleep, lambda: next(times))
        self.assertEqual((upload.fenced_at, upload.fence_ended_at), ([10.0, 10.5, 11.0], 12.25))
        stats = ledger.Stats()
        stats.record(upload.answers, upload.fenced_at, upload.fence_ended_at)
        stats.record(*self.fenced_upload([20.0], 20.5))
        self.assertEqual((stats.acknowledged, stats.fenced, stats.fenced_window_max), (2, 4, 2.25))

    def test_retries_after_the_fence_do_not_lengthen_the_window(self):
        times = iter([10.0, 11.0, 99.0])
        self.state.fail = [(503, "tenant_moving"), 503]
        upload = ledger.upload_one(self.api, "folder", "base", b"x", no_sleep, lambda: next(times))
        self.assertEqual((upload.answers[-1].status, upload.fence_ended_at), (201, 11.0))

    def test_an_upload_never_fenced_has_no_window(self):
        upload = ledger.upload_one(self.api, "folder", "base", b"x", no_sleep, lambda: 1 / 0)
        self.assertIsNone(upload.fence_ended_at)
        stats = ledger.Stats()
        stats.record(upload.answers, upload.fenced_at, upload.fence_ended_at)
        self.assertEqual((stats.fenced, stats.fenced_window_max), (0, 0.0))

    def fenced_upload(self, fenced_at, ended_at):
        return [Response(503)] * len(fenced_at) + [Response(201)], fenced_at, ended_at

    def test_a_503_of_another_code_uses_up_the_attempts(self):
        self.state.fail = [(503, "shard_unavailable")] * ledger.UPLOAD_ATTEMPTS
        stats = self.run_uploads(1)
        self.assertEqual((stats.acknowledged, stats.final_5xx, stats.fenced), (0, 1, 0))

    def test_a_client_error_is_not_retried(self):
        self.state.fail = [409]
        stats = self.run_uploads(1)
        self.assertEqual((stats.requests, stats.final_other), (1, 1))

    def test_verify_passes_when_every_entry_downloads_unchanged(self):
        self.run_uploads(2)
        result = ledger.verify_entries(self.api, self.entries(), no_sleep)
        self.assertEqual((result["checked"], result["ok"]), (2, True))

    def test_verify_retries_a_transient_failure(self):
        self.run_uploads(1)
        self.state.fail = [503, 0]
        self.assertTrue(ledger.verify_entries(self.api, self.entries(), no_sleep)["ok"])

    def test_verify_reports_a_lost_and_a_changed_upload(self):
        self.run_uploads(2)
        gone, changed = self.entries()
        del self.state.files[gone["fileId"]]
        self.state.files[changed["fileId"]] = b"other"
        result = ledger.verify_entries(self.api, self.entries(), no_sleep)
        self.assertFalse(result["ok"])
        self.assertEqual([lost["fileId"] for lost in result["lost"]], [gone["fileId"]])
        self.assertEqual(result["lost"][0]["status"], 404)
        self.assertEqual([bad["fileId"] for bad in result["mismatched"]], [changed["fileId"]])

    def test_an_empty_ledger_fails(self):
        self.assertFalse(ledger.verify_entries(self.api, [], no_sleep)["ok"])

    def test_prepare_creates_a_folder_under_the_personal_root(self):
        folder = ledger.create_folder(self.api, "chaos-test")
        self.assertTrue(folder)
        self.assertIn(("GET", "/v1/drives"), self.state.requests)


class FailoverTest(unittest.TestCase):
    def test_a_request_without_an_answer_moves_to_the_next_url(self):
        server, state, url = stub_server.serve()
        try:
            api = Api(["http://127.0.0.1:9", url], "token", timeout=2)
            answers = with_retries(lambda: api.request("GET", "/v1/drives"), 3, 0, no_sleep)
            self.assertEqual([answer.status for answer in answers], [0, 200])
        finally:
            server.shutdown()
            server.server_close()

    def test_retries_stop_at_the_first_lasting_answer(self):
        answers = iter([Response(502), Response(404), Response(200)])
        self.assertEqual([a.status for a in with_retries(lambda: next(answers), 5, 0, no_sleep)], [502, 404])


if __name__ == "__main__":
    unittest.main()
