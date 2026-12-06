#!/usr/bin/env python3
"""Webhook receiver for the phase-5 exit gate (tests/events/gate.sh, web/tests/stack/webhooks.spec.ts).

It verifies every delivery with the `verify` function of docs/api/webhooks.md's receiver example
(loaded from the document, so the gate checks the documented code against the server's real
signing) and answers 204 when the signature holds, 401 otherwise.

    receiver.py PORT

- `PUT /secret` with the subscription's `whsec_…` secret as the body arms the receiver; until
  then every delivery is refused (401).
- `GET /deliveries` lists the verified deliveries (`webhookId`, `type`, `fileId`) and the count
  of refused ones, as JSON.
- Any other `POST` is a delivery.

Standard library only; listens on 127.0.0.1.
"""

import json
import pathlib
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

DOC = pathlib.Path(__file__).resolve().parents[2] / "docs" / "api" / "webhooks.md"


def documented_verify():
    """The `verify` function of the doc's "Verifying a delivery" example."""
    section = DOC.read_text().split("## Verifying a delivery", 1)[1]
    code = section.split("```python\n", 1)[1].split("\n```", 1)[0]
    namespace = {"__name__": "documented_receiver"}
    exec(compile(code, str(DOC), "exec"), namespace)  # noqa: S102 - our own document
    return namespace["verify"]


verify = documented_verify()
state = {"secret": None, "verified": [], "refused": 0}
lock = threading.Lock()


class Receiver(BaseHTTPRequestHandler):
    def _body(self):
        return self.rfile.read(int(self.headers.get("content-length", 0)))

    def _answer(self, status, payload=None):
        data = b"" if payload is None else json.dumps(payload).encode()
        self.send_response(status)
        if payload is not None:
            self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_PUT(self):
        if self.path != "/secret":
            return self._answer(404)
        with lock:
            state["secret"] = self._body().decode().strip()
        self._answer(204)

    def do_GET(self):
        if self.path != "/deliveries":
            return self._answer(404)
        with lock:
            self._answer(200, {"verified": state["verified"], "refused": state["refused"]})

    def do_POST(self):
        body = self._body()
        headers = {name.lower(): value for name, value in self.headers.items()}
        with lock:
            secret = state["secret"]
            if secret is None or not verify(secret, headers, body):
                state["refused"] += 1
                return self._answer(401)
            event = json.loads(body)
            state["verified"].append(
                {
                    "webhookId": headers["webhook-id"],
                    "type": event["type"],
                    "fileId": event["data"].get("fileId"),
                }
            )
        self._answer(204)

    def log_message(self, format, *args):  # noqa: A002 - the base class's signature
        sys.stderr.write("receiver: " + format % args + "\n")


if __name__ == "__main__":
    ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), Receiver).serve_forever()
