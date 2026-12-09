"""What the chaos tools share: a small HTTP client over the public API, and JSON output.

Standard library only: the tools run in the chaos client pod (a plain python:slim image) and on
the machine that drives a run. docs/ops/chaos.md describes the harness.
"""

from __future__ import annotations

import json
import time
import urllib.error
import urllib.request
from dataclasses import dataclass
from pathlib import Path


@dataclass
class Response:
    """One HTTP answer. `status` is 0 when no answer arrived (refused, reset, timed out)."""

    status: int
    body: bytes = b""

    @property
    def transient(self) -> bool:
        """A failure worth retrying: no answer, or a server error."""
        return self.status == 0 or self.status >= 500

    def json(self):
        return json.loads(self.body)


class Api:
    """The public API through one or more base URLs; a request that gets no answer moves on to
    the next URL, so a run against several local nodes survives one being killed."""

    def __init__(self, urls: list[str], token: str, timeout: float = 60.0):
        if not urls:
            raise ValueError("at least one API URL is needed")
        self.urls = [url.rstrip("/") for url in urls]
        self.token = token
        self.timeout = timeout
        self.current = 0

    def request(self, method: str, path: str, body: bytes | None = None, content_type: str | None = None) -> Response:
        headers = {"Authorization": f"Bearer {self.token}"}
        if content_type:
            headers["Content-Type"] = content_type
        response = send(method, self.urls[self.current] + path, body, headers, self.timeout)
        if response.status == 0:
            self.current = (self.current + 1) % len(self.urls)
        return response

    def json(self, method: str, path: str, payload=None) -> Response:
        body = None if payload is None else json.dumps(payload).encode()
        return self.request(method, path, body, "application/json" if body is not None else None)


def send(method: str, url: str, body: bytes | None, headers: dict, timeout: float) -> Response:
    """One request; HTTP errors are answers, network failures are status 0."""
    request = urllib.request.Request(url, data=body, headers=headers, method=method)
    try:
        with urllib.request.urlopen(request, timeout=timeout) as answer:  # noqa: S310 - our URLs
            return Response(answer.status, answer.read())
    except urllib.error.HTTPError as error:
        return Response(error.code, error.read())
    except (OSError, urllib.error.URLError):
        return Response(0)


def with_retries(call, attempts: int, pause: float, sleep=time.sleep) -> list[Response]:
    """Runs `call` until it answers without a transient failure or `attempts` are used up.
    Returns every answer, the last one deciding the outcome."""
    answers = []
    for attempt in range(attempts):
        if attempt:
            sleep(pause * attempt)
        answers.append(call())
        if not answers[-1].transient:
            break
    return answers


def read_token(path: str) -> str:
    return Path(path).read_text().strip()


def write_json(path: str | None, value) -> None:
    """Writes `value` to `path`, or to stdout when `path` is None or `-`."""
    text = json.dumps(value, indent=2, sort_keys=True) + "\n"
    if path in (None, "-"):
        print(text, end="")
    else:
        Path(path).write_text(text)


def read_jsonl(path: str) -> list[dict]:
    lines = Path(path).read_text().splitlines()
    return [json.loads(line) for line in lines if line.strip()]
