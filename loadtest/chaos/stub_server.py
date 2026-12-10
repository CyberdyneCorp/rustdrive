"""An in-memory stand-in for the few Rustdrive routes the chaos tools call, for their unit tests.

Uploads, downloads, folders, drives and a webhook delivery log. `fail` queues answers to give
instead of the real ones (a status, 0 to drop the connection, or a `(status, code)` pair for a
problem with that `code`), so the tests inject the failures a chaos run produces.
"""

from __future__ import annotations

import json
import threading
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse


class StubState:
    def __init__(self):
        self.files: dict[str, bytes] = {}
        self.names: set[tuple[str, str]] = set()
        self.root = str(uuid.uuid4())
        self.fail: list[int | tuple[int, str]] = []
        self.requests: list[tuple[str, str]] = []
        self.deliveries: list[dict] = []
        self.subscriptions: list[dict] = []
        self.lock = threading.Lock()


class StubHandler(BaseHTTPRequestHandler):
    state: StubState

    def _answer(self, status: int, payload=None, raw: bytes | None = None):
        body = raw if raw is not None else (b"" if payload is None else json.dumps(payload).encode())
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def _injected(self) -> bool:
        with self.state.lock:
            self.state.requests.append((self.command, self.path))
            if not self.state.fail:
                return False
            injected = self.state.fail.pop(0)
        status, code = injected if isinstance(injected, tuple) else (injected, None)
        if status == 0:
            self.close_connection = True
            self.connection.close()
        else:
            self._answer(status, {"error": "injected", **({"code": code} if code else {})})
        return True

    def _body(self) -> bytes:
        return self.rfile.read(int(self.headers.get("content-length", 0)))

    def do_GET(self):  # noqa: N802 - the base class's name
        if self._injected():
            return
        url = urlparse(self.path)
        parts = url.path.strip("/").split("/")
        if url.path == "/v1/drives":
            return self._answer(200, {"drives": [{"kind": "personal", "rootId": self.state.root}]})
        if len(parts) == 4 and parts[:2] == ["v1", "files"] and parts[3] == "content":
            content = self.state.files.get(parts[2])
            return self._answer(404, {}) if content is None else self._answer(200, raw=content)
        if len(parts) == 4 and parts[:2] == ["v1", "webhooks"] and parts[3] == "deliveries":
            return self._deliveries(parse_qs(url.query))
        return self._answer(404, {})

    def _deliveries(self, query):
        start = int(query.get("pageToken", ["0"])[0])
        page = self.state.deliveries[start : start + 2]
        token = str(start + 2) if start + 2 < len(self.state.deliveries) else None
        self._answer(200, {"deliveries": page, **({"nextPageToken": token} if token else {})})

    def do_POST(self):  # noqa: N802
        if self._injected():
            return
        url = urlparse(self.path)
        body = self._body()
        if url.path == "/v1/webhooks":
            created = {"id": str(uuid.uuid4()), "secret": "whsec_c3R1Yg==", **json.loads(body)}
            self.state.subscriptions.append(created)
            return self._answer(201, created)
        if url.path != "/v1/files":
            return self._answer(404, {})
        query = parse_qs(url.query)
        if "uploadType" not in query:
            request = json.loads(body)
            return self._answer(201, {"id": str(uuid.uuid4()), "name": request["name"], "kind": request["kind"]})
        key = (query["parentId"][0], query["name"][0])
        if key in self.state.names:
            return self._answer(409, {"error": "name_conflict"})
        file_id = str(uuid.uuid4())
        self.state.names.add(key)
        self.state.files[file_id] = body
        self._answer(201, {"id": file_id, "name": key[1], "size": len(body)})

    def log_message(self, format, *args):  # noqa: A002 - the base class's signature
        pass


def serve() -> tuple[ThreadingHTTPServer, StubState, str]:
    """Starts a stub on a free local port; returns the server, its state and its base URL."""
    state = StubState()
    handler = type("Handler", (StubHandler,), {"state": state})
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server, state, f"http://127.0.0.1:{server.server_address[1]}"
