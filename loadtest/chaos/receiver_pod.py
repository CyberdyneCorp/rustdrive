#!/usr/bin/env python3
"""Serves the phase-5 webhook receiver (`tests/events/receiver.py`) on every interface, so the
worker pods of a cluster reach it through a Service (task 5.3).

    receiver_pod.py PORT [RECEIVER]

RECEIVER is the path of `receiver.py` (default: the repository layout, `tests/events/` beside
this directory's `loadtest/`). It verifies deliveries with the documented receiver example of
`docs/api/webhooks.md`, found from its own location, so the two files keep their repository
layout in the pod. The receiver itself listens on 127.0.0.1 only; this wrapper reuses its handler
and state.
"""

from __future__ import annotations

import importlib.util
import sys
from http.server import ThreadingHTTPServer
from pathlib import Path

DEFAULT_RECEIVER = Path(__file__).resolve().parents[2] / "tests" / "events" / "receiver.py"


def load_receiver(path: Path):
    spec = importlib.util.spec_from_file_location("events_receiver", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def main(argv: list[str]) -> int:
    if not argv or len(argv) > 2:
        print("usage: receiver_pod.py PORT [RECEIVER]", file=sys.stderr)
        return 64
    receiver = load_receiver(Path(argv[1]) if len(argv) > 1 else DEFAULT_RECEIVER)
    ThreadingHTTPServer(("0.0.0.0", int(argv[0])), receiver.Receiver).serve_forever()  # noqa: S104 - a pod
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
