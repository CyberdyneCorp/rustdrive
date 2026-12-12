"""Tests of the change-cursor check: python3 -m unittest discover -s loadtest/chaos"""

import json
import unittest
from urllib.parse import parse_qs, urlparse

import cursor
from common import Response


class FakeApi:
    """Serves `pages` in order, one per `GET /v1/changes`, and records the cursors asked for."""

    def __init__(self, pages):
        self.pages = list(pages)
        self.cursors = []

    def request(self, method, path, body=None, content_type=None):
        self.cursors.append(parse_qs(urlparse(path).query)["cursor"][0])
        return self.pages.pop(0)


def page(changes, next_cursor, up_to_date):
    body = {"changes": changes, "nextCursor": next_cursor, "upToDate": up_to_date}
    return Response(200, json.dumps(body).encode())


def created(file_id):
    return {"kind": "file.created", "fileId": file_id}


class ReadFeedTest(unittest.TestCase):
    def test_pages_from_the_cursor_until_up_to_date(self):
        api = FakeApi([page([created("a")], "c1", False), page([], "c2", False), page([created("b")], "c3", True)])
        changes, failure, pages = cursor.read_feed(api, "c0", sleep=lambda _: None)
        self.assertEqual([c["fileId"] for c in changes], ["a", "b"])
        self.assertEqual((failure, pages, api.cursors), (None, 3, ["c0", "c1", "c2"]))

    def test_a_503_is_retried(self):
        api = FakeApi([Response(503, b"{}"), page([created("a")], "c1", True)])
        changes, failure, _ = cursor.read_feed(api, "c0", sleep=lambda _: None)
        self.assertEqual((len(changes), failure), (1, None))

    def test_an_expired_or_refused_cursor_is_the_failure(self):
        for status in (400, 410):
            _, failure, pages = cursor.read_feed(FakeApi([Response(status, b"{}")]), "c0", sleep=lambda _: None)
            self.assertEqual((failure, pages), (status, 1))


class ContinuityTest(unittest.TestCase):
    def test_every_upload_once_passes(self):
        changes = [created("a"), {"kind": "file.renamed", "fileId": "a"}, created("b"), created("other")]
        self.assertTrue(cursor.continuity(changes, ["a", "b"], None, 2)["ok"])

    def test_a_missing_or_repeated_upload_fails(self):
        result = cursor.continuity([created("a"), created("a")], ["a", "b"], None, 1)
        self.assertEqual((result["missing"], result["repeated"]), (["b"], ["a"]))
        self.assertFalse(result["ok"])

    def test_a_failed_feed_or_an_empty_ledger_fails(self):
        self.assertFalse(cursor.continuity([created("a")], ["a"], 410, 1)["ok"])
        self.assertFalse(cursor.continuity([], [], None, 1)["ok"])


if __name__ == "__main__":
    unittest.main()
