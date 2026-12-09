"""Tests for scripts/scan_telemetry.py: python3 -m unittest discover -s scripts"""

from __future__ import annotations

import io
import tempfile
import threading
import unittest
import urllib.request
from contextlib import redirect_stderr, redirect_stdout
from http.server import ThreadingHTTPServer
from pathlib import Path

from scan_telemetry import findings, main, receiver

JWT = b"eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiJhbGljZSJ9.c2lnbmF0dXJlLXZhbHVl"
S3_SECRET = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567ABCDEFGH"
APP_PASSWORD = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"

# What clean telemetry looks like: IDs, hashes, redacted values.
CLEAN_LOG = (
    b'{"level":"INFO","message":"request failed","authorization":"[redacted]",'
    b'"detail":"Bearer [redacted]","trace_id":"0af7651916cd43dd8448eb211c80319c",'
    b'"request_id":"9b2f6c1e-7a51-4b0e-9f43-1c1a8d2c3e4f","key_id":"RDKABCDEFGHIJKLMNOPQ",'
    b'"sha256":"5a5ecf23529ccf93135bc7e5b0c1cd5126ecf5f2672e22eed1556a0ab74abb87"}\n'
)


def run(argv: list[str]) -> tuple[int, str]:
    err = io.StringIO()
    with redirect_stdout(io.StringIO()), redirect_stderr(err):
        status = main(argv)
    return status, err.getvalue()


class Findings(unittest.TestCase):
    def test_clean_telemetry_has_no_findings(self):
        self.assertEqual(findings(CLEAN_LOG, [b"twelve bytes"]), [])

    def test_every_credential_shape_is_found(self):
        for value, kind in [
            (JWT, "json web token"),
            (b"Authorization: Bearer abcdefgh12345", "bearer token"),
            (S3_SECRET, "credential secret"),
            (APP_PASSWORD, "credential secret"),
        ]:
            with self.subTest(kind=kind):
                found = findings(b"\x0a\x12prefix " + value + b" suffix", [])
                self.assertEqual([k for k, _ in found], [kind])

    def test_needles_are_found_inside_binary_data(self):
        data = b"\x00\x0a\x0ftwelve bytes\x12\x03abc"
        self.assertEqual(findings(data, [b"twelve bytes"]), [("needle #1", 3)])


class Command(unittest.TestCase):
    def setUp(self):
        self.dir = Path(tempfile.mkdtemp())
        (self.dir / "server.log").write_bytes(CLEAN_LOG)
        (self.dir / "spans").mkdir()
        (self.dir / "spans" / "spans-00001.pb").write_bytes(b"\x0a\x05hello")

    def test_the_scan_passes_on_clean_files(self):
        status, err = run(["scan", "--needle", "open sesame", str(self.dir)])
        self.assertEqual(status, 0, err)

    def test_the_scan_fails_on_a_planted_secret_without_printing_it(self):
        (self.dir / "spans" / "spans-00002.pb").write_bytes(b"\x0a\x0bopen sesame")
        status, err = run(["scan", "--needle", "open sesame", str(self.dir)])
        self.assertEqual(status, 1)
        self.assertIn("spans-00002.pb: needle #1 at byte 2", err)
        self.assertNotIn("open sesame", err)

    def test_the_scan_fails_on_a_planted_token_in_the_log(self):
        (self.dir / "server.log").write_bytes(CLEAN_LOG + b'{"token":"' + JWT + b'"}\n')
        status, err = run(["scan", str(self.dir)])
        self.assertEqual(status, 1)
        self.assertIn("json web token", err)

    def test_nothing_to_scan_is_an_error(self):
        status, _ = run(["scan", str(self.dir / "missing")])
        self.assertEqual(status, 2)

    def test_a_missing_path_fails_even_beside_a_clean_file(self):
        status, err = run(["scan", str(self.dir / "server.log"), str(self.dir / "missing")])
        self.assertEqual(status, 2)
        self.assertIn("missing: no file to scan", err)

    def test_an_empty_span_directory_fails_even_beside_a_clean_file(self):
        (self.dir / "empty").mkdir()
        status, err = run(["scan", str(self.dir / "server.log"), str(self.dir / "empty")])
        self.assertEqual(status, 2)
        self.assertIn("empty: no file to scan", err)

    def test_short_needles_are_refused(self):
        with self.assertRaises(SystemExit):
            run(["scan", "--needle", "abc", str(self.dir)])


class Receiver(unittest.TestCase):
    def test_each_export_is_written_and_answered(self):
        out = Path(tempfile.mkdtemp()) / "spans"
        server = ThreadingHTTPServer(("127.0.0.1", 0), receiver(out))
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            url = f"http://127.0.0.1:{server.server_port}/v1/traces"
            request = urllib.request.Request(url, data=b"\x0a\x01x", method="POST")
            with urllib.request.urlopen(request, timeout=5) as response:
                self.assertEqual(response.status, 200)
        finally:
            server.shutdown()
            server.server_close()
        self.assertEqual([p.read_bytes() for p in sorted(out.iterdir())], [b"\x0a\x01x"])


if __name__ == "__main__":
    unittest.main()
