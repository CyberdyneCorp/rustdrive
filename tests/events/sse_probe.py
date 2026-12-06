#!/usr/bin/env python3
"""Cross-node change stream probe (phase 5, task 1.5), run by tests/events/two-nodes.sh.

Opens `GET /v1/changes/watch` on node A, commits changes through node B (uploads and renames) and
checks that each change reaches the stream on A within the deadline. A stream polls every 5 s
without a wake-up, so several commits in a row inside 2 s show that B's post-commit NOTIFY woke
A, not the poll.

    sse_probe.py --watch http://127.0.0.1:18301 --commit http://127.0.0.1:18302 \
        --token "$RUSTDRIVE_TOKEN" --root <folder id> [--rounds 5] [--deadline 2]

Standard library only. Exits non-zero, naming the change, when one arrives late or never.
"""

import argparse
import http.client
import json
import queue
import sys
import threading
import time
import urllib.parse
import urllib.request


def open_stream(base, token):
    """Connects to the change stream and returns the response once its `retry:` line arrived."""
    url = urllib.parse.urlsplit(base)
    conn = http.client.HTTPConnection(url.hostname, url.port, timeout=60)
    conn.request(
        "GET",
        "/v1/changes/watch",
        headers={"Authorization": f"Bearer {token}", "Accept": "text/event-stream"},
    )
    response = conn.getresponse()
    if response.status != 200:
        raise SystemExit(f"watch answered {response.status}: {response.read()[:500]!r}")
    first = response.readline().decode()
    if not first.startswith("retry:"):
        raise SystemExit(f"the stream did not start with retry: {first!r}")
    return response


def read_events(response, events):
    """Puts (arrival time, change) for every `data:` line of the stream."""
    for raw in response:
        line = raw.decode().rstrip("\r\n")
        if line.startswith("data:"):
            events.put((time.monotonic(), json.loads(line[5:].strip())))


def call(base, token, method, path, body=b"", content_type="text/plain"):
    request = urllib.request.Request(base + path, data=body, method=method)
    request.add_header("Authorization", f"Bearer {token}")
    request.add_header("Content-Type", content_type)
    with urllib.request.urlopen(request, timeout=10) as response:
        return json.load(response)


def wait_for(events, kind, file_id, committed_at, deadline):
    """Seconds from the commit to the change on the stream; fails past the deadline."""
    while True:
        remaining = committed_at + deadline - time.monotonic()
        try:
            arrived, change = events.get(timeout=max(remaining, 0.01))
        except queue.Empty:
            raise SystemExit(f"{kind} of {file_id} did not reach node A within {deadline} s")
        if change.get("kind") == kind and change.get("fileId") == file_id:
            latency = arrived - committed_at
            if latency > deadline:
                raise SystemExit(f"{kind} of {file_id} reached node A after {latency:.2f} s")
            return latency


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--watch", required=True, help="node A, where the stream is open")
    parser.add_argument("--commit", required=True, help="node B, where changes are committed")
    parser.add_argument("--token", required=True)
    parser.add_argument("--root", required=True, help="the folder uploads go to")
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--deadline", type=float, default=2.0)
    args = parser.parse_args()

    events = queue.Queue()
    stream = open_stream(args.watch, args.token)
    threading.Thread(target=read_events, args=(stream, events), daemon=True).start()

    worst = 0.0
    for n in range(args.rounds):
        name = f"two-nodes-{n}-{time.time_ns()}.txt"
        query = urllib.parse.urlencode({"uploadType": "media", "parentId": args.root, "name": name})
        file = call(args.commit, args.token, "POST", f"/v1/files?{query}", b"from node B\n")
        latency = wait_for(events, "file.created", file["id"], time.monotonic(), args.deadline)
        worst = max(worst, latency)

        body = json.dumps({"name": f"renamed-{name}"}).encode()
        call(args.commit, args.token, "PATCH", f"/v1/files/{file['id']}", body, "application/json")
        latency = wait_for(events, "file.renamed", file["id"], time.monotonic(), args.deadline)
        worst = max(worst, latency)
    print(f"{2 * args.rounds} changes committed on node B reached node A; worst {worst:.3f} s")


if __name__ == "__main__":
    sys.exit(main())
