"""Tests of the exactly-once webhook check: python3 -m unittest discover -s loadtest/chaos"""

import base64
import hashlib
import hmac
import json
import threading
import time
import unittest
from http.server import ThreadingHTTPServer

import receiver_pod
import stub_server
import webhooks
from common import Api, send

SECRET = "whsec_" + base64.b64encode(b"k" * 32).decode()


def arrival(webhook_id, file_id, kind="file.created"):
    return {"webhookId": webhook_id, "type": kind, "fileId": file_id}


def logged(webhook_id, status="succeeded"):
    return {"webhookId": webhook_id, "kind": "file.created", "attempt": 1, "status": status}


class EvaluateTest(unittest.TestCase):
    def test_one_delivery_per_file_logged_once_passes(self):
        receiver = {"verified": [arrival("msg_a", "f1"), arrival("msg_b", "f2")], "refused": 0}
        result = webhooks.evaluate(["f1", "f2"], receiver, [logged("msg_a"), logged("msg_b")])
        self.assertTrue(result["ok"], result)

    def test_a_file_without_a_delivery_fails(self):
        receiver = {"verified": [arrival("msg_a", "f1")], "refused": 0}
        result = webhooks.evaluate(["f1", "f2"], receiver, [logged("msg_a")])
        self.assertEqual(result["missing"], ["f2"])
        self.assertFalse(result["ok"])

    def test_a_redelivery_under_the_same_webhook_id_is_reported_and_passes(self):
        # The worker died after the receiver answered and before it recorded the success: the
        # retry carries the same webhook-id, which the receiver deduplicates on (at-least-once).
        receiver = {"verified": [arrival("msg_a", "f1"), arrival("msg_a", "f1")], "refused": 0}
        log = [logged("msg_a", "failed"), logged("msg_a")]
        result = webhooks.evaluate(["f1"], receiver, log)
        self.assertEqual(result["redelivered"], {"msg_a": 2})
        self.assertTrue(result["ok"], result)

    def test_two_webhook_ids_for_one_file_fail(self):
        receiver = {"verified": [arrival("msg_a", "f1"), arrival("msg_b", "f1")], "refused": 0}
        result = webhooks.evaluate(["f1"], receiver, [logged("msg_a"), logged("msg_b")])
        self.assertEqual(result["split"], ["f1"])
        self.assertFalse(result["ok"])

    def test_an_arrival_the_server_did_not_log_as_succeeded_fails(self):
        receiver = {"verified": [arrival("msg_a", "f1")], "refused": 0}
        result = webhooks.evaluate(["f1"], receiver, [logged("msg_a", "failed")])
        self.assertEqual(result["unlogged"], ["msg_a"])
        self.assertFalse(result["ok"])

    def test_a_delivery_logged_as_succeeded_twice_fails(self):
        receiver = {"verified": [arrival("msg_a", "f1")], "refused": 0}
        result = webhooks.evaluate(["f1"], receiver, [logged("msg_a"), logged("msg_a")])
        self.assertEqual(result["logged_twice"], ["msg_a"])
        self.assertFalse(result["ok"])

    def test_a_refused_delivery_fails(self):
        receiver = {"verified": [arrival("msg_a", "f1")], "refused": 1}
        self.assertFalse(webhooks.evaluate(["f1"], receiver, [logged("msg_a")])["ok"])

    def test_failed_attempts_before_the_success_are_fine(self):
        receiver = {"verified": [arrival("msg_a", "f1")], "refused": 0}
        log = [logged("msg_a", "failed"), logged("msg_a")]
        self.assertTrue(webhooks.evaluate(["f1"], receiver, log)["ok"])

    def test_deliveries_of_files_outside_the_ledger_are_not_expected(self):
        receiver = {"verified": [arrival("msg_a", "f1"), arrival("msg_x", "unacknowledged")], "refused": 0}
        result = webhooks.evaluate(["f1"], receiver, [logged("msg_a"), logged("msg_x")])
        self.assertTrue(result["ok"], result)

    def test_nothing_expected_fails(self):
        self.assertFalse(webhooks.evaluate([], {"verified": [], "refused": 0}, [])["ok"])


class ReceiverTest(unittest.TestCase):
    """The phase-5 receiver served by receiver_pod.py, armed and read as `check` does."""

    def setUp(self):
        module = receiver_pod.load_receiver(receiver_pod.DEFAULT_RECEIVER)
        module.state.update({"secret": None, "verified": [], "refused": 0})
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), module.Receiver)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()

    def deliver(self, webhook_id, file_id):
        body = json.dumps({"type": "file.created", "timestamp": "2026-12-08T00:00:00Z", "data": {"fileId": file_id}}).encode()
        stamp = str(int(time.time()))
        key = base64.b64decode(SECRET.removeprefix("whsec_"))
        signed = f"{webhook_id}.{stamp}.".encode() + body
        signature = base64.b64encode(hmac.new(key, signed, hashlib.sha256).digest()).decode()
        headers = {"webhook-id": webhook_id, "webhook-timestamp": stamp, "webhook-signature": f"v1,{signature}"}
        return send("POST", self.url + "/rustdrive", body, headers, 5).status

    def test_armed_receiver_counts_verified_deliveries(self):
        self.assertEqual(self.deliver("msg_early", "f0"), 401)
        webhooks.arm_receiver(self.url, SECRET)
        self.assertEqual(self.deliver("msg_a", "f1"), 204)
        state = webhooks.wait_for_deliveries(self.url, ["f1"], timeout=5)
        self.assertEqual(state["verified"], [arrival("msg_a", "f1")])
        self.assertEqual(state["refused"], 1)


class ApiTest(unittest.TestCase):
    def setUp(self):
        self.server, self.state, url = stub_server.serve()
        self.api = Api([url], "token", timeout=5)

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()

    def test_subscribe_filters_file_created_in_the_ledger_folder(self):
        created = webhooks.subscribe(self.api, "folder-1", "http://receiver:8080/rustdrive")
        self.assertEqual(created["filter"], {"kinds": ["file.created"], "folderIds": ["folder-1"]})
        self.assertEqual(created["targetUrl"], "http://receiver:8080/rustdrive")

    def test_the_delivery_log_is_read_across_pages(self):
        self.state.deliveries = [logged(f"msg_{n}") for n in range(5)]
        self.assertEqual(len(webhooks.delivery_log(self.api, "sub")), 5)

    def test_the_verdict_waits_for_the_log_to_catch_up(self):
        receiver = {"verified": [arrival("msg_a", "f1")], "refused": 0}
        sleeps = []

        def sleep(seconds):
            sleeps.append(seconds)
            self.state.deliveries = [logged("msg_a")]

        result = webhooks.settled_verdict(self.api, "sub", ["f1"], receiver, sleep=sleep)
        self.assertTrue(result["ok"], result)
        self.assertEqual(len(sleeps), 1)


if __name__ == "__main__":
    unittest.main()
